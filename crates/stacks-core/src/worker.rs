//! Background worker: a single process (guarded by a file lock) drains the job queue.

use crate::convert;
use crate::error::{Error, Result};
use crate::index::Job;
use crate::library::Library;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn lock_path(lib: &Library) -> PathBuf {
    lib.state_dir().join("worker.lock")
}

/// Try to become the worker. Returns the held lock file (released on drop).
pub fn try_lock(lib: &Library) -> Result<Option<File>> {
    let f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path(lib))?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

pub fn is_running(lib: &Library) -> bool {
    matches!(try_lock(lib), Ok(None))
}

/// Process queued jobs. With `exit_when_idle`, returns once the queue is empty.
pub fn run(lib: &mut Library, exit_when_idle: bool, log: &mut dyn FnMut(&str)) -> Result<usize> {
    let Some(mut lock) = try_lock(lib)? else {
        return Err(Error::conflict("another worker is already running"));
    };
    let stale = lib.index.requeue_stale()?;
    if stale > 0 {
        log(&format!("requeued {stale} interrupted job(s)"));
    }
    let mut n = 0;
    loop {
        match lib.index.claim_job()? {
            Some(job) => {
                run_job(lib, &job, log);
                n += 1;
            }
            None if exit_when_idle => {
                // Release the lock, then look once more: a job enqueued while we held the
                // lock would otherwise be stranded (its `add` saw a running worker).
                drop(lock);
                if lib.index.pending_jobs()? == 0 {
                    break;
                }
                match try_lock(lib)? {
                    Some(l) => lock = l,
                    None => break, // another worker took over
                }
            }
            None => std::thread::sleep(Duration::from_secs(2)),
        }
    }
    Ok(n)
}

fn run_job(lib: &mut Library, job: &Job, log: &mut dyn FnMut(&str)) {
    let started = Instant::now();
    let result = match job.kind.as_str() {
        "convert" => {
            if !lib.item_exists(&job.item_id) {
                Err(Error::not_found(format!(
                    "item {} no longer exists",
                    job.item_id
                )))
            } else {
                convert::convert_item(lib, &job.item_id, log).map(|o| {
                    format!(
                        "{}: done via {} ({} images, ~{} tokens)",
                        o.id, o.converter, o.images, o.tokens
                    )
                })
            }
        }
        other => Err(Error::invalid(format!("unknown job kind '{other}'"))),
    };
    let secs = started.elapsed().as_secs();
    match result {
        Ok(msg) => {
            log(&format!("job {} {msg} in {secs}s", job.id));
            let _ = lib.index.finish_job(job.id, None);
        }
        Err(e) => {
            log(&format!(
                "job {} failed after {secs}s: {}",
                job.id,
                e.message.lines().next().unwrap_or("")
            ));
            let _ = lib.index.finish_job(job.id, Some(&e.message));
        }
    }
}

/// Start a detached worker (`<exe> --library <root> worker --exit-when-idle`) if none is running.
pub fn ensure_running(lib: &Library, exe: &Path) -> Result<bool> {
    if is_running(lib) {
        return Ok(false);
    }
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(lib.state_dir().join("logs/worker.log"))?;
    let mut cmd = Command::new(exe);
    cmd.arg("--library")
        .arg(&lib.root)
        .arg("worker")
        .arg("--exit-when-idle")
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn()?;
    Ok(true)
}

/// Block until a job finishes. Returns the final job record.
pub fn wait_for(lib: &Library, job_id: i64, timeout: Option<Duration>) -> Result<Job> {
    let start = Instant::now();
    let mut last_check_worker = Instant::now();
    loop {
        let job = lib
            .index
            .job(job_id)?
            .ok_or_else(|| Error::not_found(format!("job {job_id} vanished")))?;
        if job.status == "done" || job.status == "failed" {
            return Ok(job);
        }
        if let Some(t) = timeout {
            if start.elapsed() > t {
                return Err(Error::not_ready(format!(
                    "job {job_id} still {} after {}s",
                    job.status,
                    t.as_secs()
                )));
            }
        }
        // If the worker died with our job queued, report rather than hang forever.
        if last_check_worker.elapsed() > Duration::from_secs(10) {
            last_check_worker = Instant::now();
            if !is_running(lib) {
                let job = lib.index.job(job_id)?.unwrap();
                if job.status == "done" || job.status == "failed" {
                    return Ok(job);
                }
                return Err(Error::not_ready(format!(
                    "no worker is running and job {job_id} is {}; run `stacks worker`",
                    job.status
                )));
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}
