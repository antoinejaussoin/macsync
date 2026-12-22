use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::io::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use crate::paths::{job_path, lock_path, pid_path};
use crate::schedule::now_local;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct JobInfo {
    pub pid: u32,
    pub pair_id: String,
    pub pair_name: String,
    /// `backup`, `integrity`, or `measure`.
    pub kind: String,
    pub started: String,
    #[serde(default)]
    pub queue: Vec<String>,
}

pub struct JobLock {
    file: File,
}

impl JobLock {
    pub fn try_acquire() -> io::Result<Option<Self>> {
        let path = lock_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&path)?;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::WouldBlock
                || err.raw_os_error() == Some(libc::EWOULDBLOCK)
                || err.raw_os_error() == Some(libc::EAGAIN)
            {
                return Ok(None);
            }
            return Err(err);
        }
        Ok(Some(Self { file }))
    }
}

impl Drop for JobLock {
    fn drop(&mut self) {
        let _ = unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
        let _ = std::fs::remove_file(job_path());
    }
}

pub fn acquire_wait(cancel: &AtomicBool) -> Result<JobLock, String> {
    loop {
        match JobLock::try_acquire() {
            Ok(Some(lock)) => return Ok(lock),
            Ok(None) => {
                if cancel.load(Ordering::SeqCst) {
                    return Err("cancelled while waiting for job lock".into());
                }
                thread::sleep(Duration::from_millis(200));
            }
            Err(e) => return Err(format!("job lock: {e}")),
        }
    }
}

pub fn write_job(info: &JobInfo) -> io::Result<()> {
    let path = job_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = serde_json_like(info)?;
    std::fs::write(path, text)
}

fn serde_json_like(info: &JobInfo) -> io::Result<String> {
    toml::to_string_pretty(info).map_err(|e| io::Error::new(io::ErrorKind::Other, e))
}

pub fn read_job() -> Option<JobInfo> {
    let text = std::fs::read_to_string(job_path()).ok()?;
    toml::from_str(&text).ok()
}

pub fn write_daemon_pid() -> io::Result<()> {
    let path = pid_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut f = File::create(path)?;
    write!(f, "{}", std::process::id())?;
    Ok(())
}

pub fn clear_daemon_pid() {
    let _ = std::fs::remove_file(pid_path());
}

pub fn read_daemon_pid() -> Option<u32> {
    let text = std::fs::read_to_string(pid_path()).ok()?;
    text.trim().parse().ok()
}

pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let rc = unsafe { libc::kill(pid as i32, 0) };
    if rc == 0 {
        return true;
    }
    io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

pub fn daemon_status() -> (Option<u32>, bool) {
    match read_daemon_pid() {
        Some(pid) => (Some(pid), pid_alive(pid)),
        None => (None, false),
    }
}

pub fn signal_daemon_reload() -> Result<(), String> {
    let pid = read_daemon_pid().ok_or_else(|| "daemon pid file missing".to_string())?;
    if !pid_alive(pid) {
        return Err(format!("daemon pid {pid} is not running"));
    }
    let rc = unsafe { libc::kill(pid as i32, libc::SIGHUP) };
    if rc != 0 {
        return Err(format!(
            "could not SIGHUP daemon pid {pid}: {}",
            io::Error::last_os_error()
        ));
    }
    Ok(())
}

pub fn job_started_now() -> String {
    now_local().format("%Y-%m-%dT%H:%M:%S").to_string()
}

pub fn lock_busy() -> bool {
    matches!(JobLock::try_acquire(), Ok(None))
}
