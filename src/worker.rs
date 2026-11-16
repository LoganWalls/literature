//! The conversion worker. Items whose `[stacks.conversion] status` is `pending` form the queue;
//! one worker process at a time (holding `.stacks/worker.lock`) drains it, oldest first.

use crate::convert::{self, log};
use crate::error::Result;
use crate::library::Library;
use crate::meta::{Conversion, Meta, Status};
use std::fs::{File, OpenOptions};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Try to become the worker; the lock is held until the returned file is dropped.
fn try_lock(lib: &Library) -> Result<Option<File>> {
    let f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lib.state("worker.lock"))?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

/// Like [`try_lock`], but retries for ~0.5s: `is_running` probes by briefly taking the lock,
/// which must not be mistaken for another worker.
fn lock(lib: &Library) -> Result<Option<File>> {
    for _ in 0..10 {
        if let Some(f) = try_lock(lib)? {
            return Ok(Some(f));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(None)
}

pub fn is_running(lib: &Library) -> bool {
    matches!(try_lock(lib), Ok(None))
}

/// Convert queued items. With `exit_when_idle`, return once the queue is empty.
/// Returns the number of items processed.
pub fn run(lib: &Library, exit_when_idle: bool) -> Result<usize> {
    let mut lock = lock(lib)?.ok_or_else(|| err!(Conflict, "another worker is already running"))?;
    lib.sync()?;
    // We hold the lock, so anything still marked running was interrupted.
    for key in lib.index.with_status("running")? {
        log(&format!("{key}: requeueing interrupted conversion"));
        set_status(
            lib,
            &key,
            Status::Running,
            Conversion {
                status: Status::Pending,
                ..Conversion::default()
            },
        );
    }
    let mut processed = 0;
    loop {
        lib.sync()?;
        if let Some(key) = lib.index.with_status("pending")?.into_iter().next() {
            process(lib, &key);
            processed += 1;
        } else if !exit_when_idle {
            std::thread::sleep(Duration::from_secs(2));
        } else {
            // Release the lock, then look once more: an item queued while we held the lock
            // would otherwise be stranded (its `add` saw a worker running and didn't start one).
            drop(lock);
            if lib.index.with_status("pending")?.is_empty() {
                break;
            }
            match self::lock(lib)? {
                Some(l) => lock = l,
                None => break, // another worker took over
            }
        }
    }
    Ok(processed)
}

fn process(lib: &Library, key: &str) {
    let claimed = lib.load(key).and_then(|mut m| {
        m.stacks.conversion.status = Status::Running;
        m.stacks.conversion.error = None;
        lib.save(&m)
    });
    if let Err(e) = claimed {
        // Unreadable meta.toml: drop it from the index so it isn't picked again.
        log(&format!("{key}: skipped: {}", e.message));
        let _ = lib.index.remove(key);
        return;
    }
    let started = Instant::now();
    let result = convert::convert_item(lib, key).unwrap_or_else(|e| Conversion {
        status: Status::Failed,
        error: Some(e.message),
        at: Some(crate::util::now()),
        ..Conversion::default()
    });
    let secs = started.elapsed().as_secs();
    match &result.error {
        None => log(&format!(
            "{key}: done via {} in {secs}s",
            result.converter.as_deref().unwrap_or("?")
        )),
        Some(e) => log(&format!(
            "{key}: failed after {secs}s: {}",
            crate::util::first_line(e)
        )),
    }
    set_status(lib, key, Status::Running, result);
}

/// Replace the conversion record if the item is still in state `expect` (a reconvert
/// requested meanwhile leaves the item pending, so it is converted again).
fn set_status(lib: &Library, key: &str, expect: Status, conversion: Conversion) {
    let update = |mut m: Meta| {
        if m.stacks.conversion.status != expect {
            return Ok(());
        }
        // Keep the previous successful conversion's details while requeued.
        if conversion.status == Status::Pending {
            m.stacks.conversion.status = Status::Pending;
        } else {
            m.stacks.conversion = conversion;
        }
        lib.save(&m)
    };
    if let Err(e) = lib.load(key).and_then(update) {
        log(&format!(
            "{key}: can't record conversion status: {}",
            e.message
        ));
    }
}

/// Start a detached worker (`<exe> --library <root> worker --exit-when-idle`) unless one is
/// running. Its output goes to `.stacks/logs/worker.log`.
pub fn spawn(lib: &Library, exe: &Path) -> Result<()> {
    if is_running(lib) {
        return Ok(());
    }
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(lib.state("logs/worker.log"))?;
    let mut cmd = Command::new(exe);
    cmd.arg("--library")
        .arg(&lib.root)
        .args(["worker", "--exit-when-idle"])
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    cmd.spawn()?;
    Ok(())
}

/// Block until an item's conversion is no longer pending or running; returns its meta.
pub fn wait(lib: &Library, key: &str, timeout: Option<Duration>) -> Result<Meta> {
    let start = Instant::now();
    let mut last_worker_check = Instant::now();
    loop {
        let m = lib.load(key)?;
        let status = m.stacks.conversion.status;
        if !matches!(status, Status::Pending | Status::Running) {
            return Ok(m);
        }
        if let Some(t) = timeout.filter(|t| start.elapsed() > *t) {
            return Err(err!(
                NotReady,
                "{key} still {} after {}s",
                status.as_str(),
                t.as_secs()
            ));
        }
        // If no worker is running, report it rather than wait forever.
        if last_worker_check.elapsed() > Duration::from_secs(10) {
            last_worker_check = Instant::now();
            if !is_running(lib) {
                let m = lib.load(key)?;
                if matches!(
                    m.stacks.conversion.status,
                    Status::Pending | Status::Running
                ) {
                    return Err(err!(
                        NotReady,
                        "{key} is {} but no worker is running; run `stacks worker`",
                        status.as_str()
                    ));
                }
                return Ok(m);
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}
