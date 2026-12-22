use chrono::NaiveDateTime;
use std::path::Path;
use std::process::Command;

use crate::config::NotifyConfig;
use crate::schedule::now_local;
use crate::state::{AppState, PairState};

const NTFY_BASE: &str = "https://ntfy.sh/";

pub fn topic_url(topic: &str) -> Option<String> {
    let topic = topic.trim();
    if topic.is_empty() {
        return None;
    }
    if topic.starts_with("http://") || topic.starts_with("https://") {
        return Some(topic.trim_end_matches('/').to_string());
    }
    Some(format!("{NTFY_BASE}{}", topic.trim_start_matches('/')))
}

fn header_value(value: &str) -> String {
    value.replace(['\r', '\n'], " ")
}

pub fn cancelled_message(message: &str) -> bool {
    matches!(message, "backup cancelled" | "integrity check cancelled")
}

/// POST to ntfy via `curl` (always present on Ubuntu and macOS; avoids rustls cross-compile).
pub fn publish(cfg: &NotifyConfig, title: &str, body: &str, tags: &str) -> Result<(), String> {
    let url = topic_url(&cfg.topic).ok_or_else(|| "notify.topic is empty".to_string())?;
    let mut cmd = Command::new("curl");
    cmd.args([
        "-fsS",
        "-X",
        "POST",
        "-H",
        &format!("Title: {}", header_value(title)),
        "-H",
        &format!("Tags: {}", header_value(tags)),
        "--max-time",
        "15",
        "-d",
        body,
    ]);
    if !cfg.token.trim().is_empty() {
        cmd.args(["-H", &format!("Authorization: Bearer {}", cfg.token.trim())]);
    }
    cmd.arg(&url);
    let output = cmd
        .output()
        .map_err(|e| format!("could not run curl (install curl): {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(format!(
            "curl failed ({}): {}",
            output.status,
            stderr.trim()
        ))
    }
}

pub fn test_message() -> (String, String) {
    let host = hostname();
    (
        "macsync test".into(),
        format!("Notifications are working (from {host})."),
    )
}

fn alert(cfg: &NotifyConfig, title: &str, body: &str, tags: &str) -> Result<(), String> {
    if !cfg.enabled() {
        return Ok(());
    }
    publish(cfg, title, body, tags)
}

/// Backup failed. Cancelled jobs are ignored. Empty topic is a no-op.
pub fn backup_failed(cfg: &NotifyConfig, pair_name: &str, error: &str) -> Result<(), String> {
    if cancelled_message(error) {
        return Ok(());
    }
    alert(
        cfg,
        &format!("Backup failed: {pair_name}"),
        error,
        "x,warning",
    )
}

/// Integrity check failed. Warnings and cancelled jobs are ignored.
pub fn integrity_failed(cfg: &NotifyConfig, pair_name: &str, message: &str) -> Result<(), String> {
    if cancelled_message(message) {
        return Ok(());
    }
    alert(
        cfg,
        &format!("Integrity check: {pair_name}"),
        message,
        "warning",
    )
}

pub fn destination_unavailable(
    cfg: &NotifyConfig,
    pair_name: &str,
    message: &str,
) -> Result<(), String> {
    alert(
        cfg,
        &format!("Destination unavailable: {pair_name}"),
        message,
        "warning,cd",
    )
}

fn hostname() -> String {
    let mut buf = [0u8; 256];
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut _, buf.len()) };
    if rc != 0 {
        return "unknown".into();
    }
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..len]).into_owned()
}

/// Destination must exist as a directory. It may be a mount point or a folder
/// on a mounted volume (e.g. `/mnt/backup/sync` when `/mnt/backup` is the mount).
/// When the volume is unplugged the path typically disappears.
pub fn destination_ok(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("{} does not exist (unmounted?)", path.display()));
    }
    if !path.is_dir() {
        return Err(format!("{} is not a directory", path.display()));
    }
    Ok(())
}

/// Whether we should send a mount alert now (first time or past remind window).
pub fn should_mount_alert(pair: &PairState, remind_hours: u32) -> bool {
    let Some(ref last) = pair.last_mount_alert else {
        return true;
    };
    let Some(prev) = NaiveDateTime::parse_from_str(last, "%Y-%m-%dT%H:%M:%S").ok() else {
        return true;
    };
    let now = now_local();
    let hours = chrono::Duration::hours(i64::from(remind_hours.max(1)));
    now - prev >= hours
}

pub fn mark_mount_alert(state: &mut AppState, pair_id: &str) {
    let p = state.pair_mut(pair_id);
    p.last_mount_alert = Some(now_local().format("%Y-%m-%dT%H:%M:%S").to_string());
}

pub fn clear_mount_alert(state: &mut AppState, pair_id: &str) {
    state.pair_mut(pair_id).last_mount_alert = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topic_url_forms() {
        assert_eq!(
            topic_url("https://ntfy.sh/abc").unwrap(),
            "https://ntfy.sh/abc"
        );
        assert_eq!(topic_url("my-topic").unwrap(), "https://ntfy.sh/my-topic");
        assert!(topic_url("").is_none());
        assert!(topic_url("   ").is_none());
    }

    #[test]
    fn cancelled_jobs_are_not_alerted() {
        assert!(cancelled_message("backup cancelled"));
        assert!(cancelled_message("integrity check cancelled"));
        assert!(!cancelled_message(
            "destination does not exist: /mnt/backup"
        ));
    }

    #[test]
    fn empty_topic_skips_failure_alerts() {
        let cfg = NotifyConfig::default();
        backup_failed(&cfg, "Photos", "rsync exited 12").unwrap();
        integrity_failed(&cfg, "Photos", "possible corruption").unwrap();
        destination_unavailable(&cfg, "Photos", "unmounted").unwrap();
    }
}
