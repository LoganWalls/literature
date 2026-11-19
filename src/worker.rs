//! The conversion worker. Items whose `[stacks.conversion] status` is `pending` form the queue;
//! one worker process at a time (holding `.stacks/worker.lock`) drains it, oldest first.

use crate::convert::{self, log};
use crate::error::Result;
use crate::library::Library;
use crate::meta::{Conversion, Meta, Status};
use std::fs::{File, OpenOptions};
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

/// Convert queued items until the queue is empty. Returns the number of items processed.
pub fn run(lib: &Library) -> Result<usize> {
    let mut lock = lock(lib)?.ok_or_else(|| err!(Conflict, "another worker is already running"))?;
    lib.sync()?;
    // We hold the lock, so anything still marked running was interrupted.
    for key in lib.index.with_status("running")? {
        log(&format!("{key}: requeueing interrupted conversion"));
        record(lib, &key, |c| c.status = Status::Pending);
    }
    let mut processed = 0;
    loop {
        lib.sync()?;
        if let Some(key) = lib.index.with_status("pending")?.into_iter().next() {
            process(lib, &key);
            processed += 1;
            continue;
        }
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
    record(lib, key, |c| *c = result);
}

/// Change the conversion record of an item that is still `running`. A reconvert requested
/// meanwhile leaves the item pending, so it is converted again.
fn record(lib: &Library, key: &str, change: impl FnOnce(&mut Conversion)) {
    let update = |mut m: Meta| {
        if m.stacks.conversion.status != Status::Running {
            return Ok(());
        }
        change(&mut m.stacks.conversion);
        lib.save(&m)
    };
    if let Err(e) = lib.load(key).and_then(update) {
        log(&format!(
            "{key}: can't record conversion status: {}",
            e.message
        ));
    }
}

/// Start a worker if `conversion` was just queued: see [`spawn`].
pub fn start(lib: &Library, conversion: &Conversion) -> Result<()> {
    match conversion.status {
        Status::Pending => spawn(lib),
        _ => Ok(()),
    }
}

/// Start a detached worker (this program, `--library <root> worker`) unless one is
/// running. Its output goes to `.stacks/logs/worker.log`.
pub fn spawn(lib: &Library) -> Result<()> {
    if is_running(lib) {
        return Ok(());
    }
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(lib.state("logs/worker.log"))?;
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg("--library")
        .arg(&lib.root)
        .arg("worker")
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
