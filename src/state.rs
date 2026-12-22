use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

use crate::schedule::now_local;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppState {
    #[serde(default)]
    pub pairs: HashMap<String, PairState>,
    /// Anchor used for catch-up after downtime (ISO local naive).
    #[serde(default)]
    pub last_scheduler_tick: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PairState {
    pub last_backup: Option<String>,
    pub last_integrity: Option<String>,
    pub last_backup_ok: Option<bool>,
    pub last_integrity_ok: Option<bool>,
    /// Last time we sent a mount/destination alert (ISO local naive).
    pub last_mount_alert: Option<String>,
    #[serde(default)]
    pub last_backup_stamp: Option<String>,
    #[serde(default)]
    pub last_backup_summary: Option<String>,
    #[serde(default)]
    pub last_backup_duration_secs: Option<u64>,
    #[serde(default)]
    pub last_integrity_message: Option<String>,
    #[serde(default)]
    pub stats: Option<PairStats>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PairStats {
    #[serde(default)]
    pub measured_at: Option<String>,
    #[serde(default)]
    pub unique_total: Option<u64>,
    #[serde(default)]
    pub unique_total_partial: bool,
    #[serde(default)]
    pub source_bytes: Option<u64>,
    #[serde(default)]
    pub source_measured_at: Option<String>,
    #[serde(default)]
    pub snapshots: HashMap<String, SnapshotStat>,
    /// Oldest-to-newest stamps that had cache entries at last measure/reconcile.
    #[serde(default)]
    pub measured_stamps: Vec<String>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SnapshotStat {
    pub unique_bytes: u64,
    #[serde(default)]
    pub files: u64,
}

impl AppState {
    pub fn load(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let text = toml::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
        let tmp = path.with_extension("toml.tmp");
        fs::write(&tmp, text)?;
        fs::rename(&tmp, path)
    }

    /// Pull in fields written by another process (the TUI) before the daemon saves.
    /// Without this, the daemon's in-memory copy overwrites measured snapshot sizes.
    pub fn merge_from_disk(&mut self, path: &Path) {
        let disk = Self::load(path);
        if disk.last_scheduler_tick.is_some() && self.last_scheduler_tick.is_none() {
            self.last_scheduler_tick = disk.last_scheduler_tick.clone();
        }
        for (id, disk_pair) in disk.pairs {
            let mem = self.pair_mut(&id);
            if disk_pair.stats.is_some() {
                mem.stats = disk_pair.stats.clone();
            }
            if newer(&disk_pair.last_backup, &mem.last_backup) {
                mem.last_backup = disk_pair.last_backup.clone();
                mem.last_backup_ok = disk_pair.last_backup_ok;
                mem.last_backup_stamp = disk_pair.last_backup_stamp.clone();
                mem.last_backup_summary = disk_pair.last_backup_summary.clone();
                mem.last_backup_duration_secs = disk_pair.last_backup_duration_secs;
            }
            if newer(&disk_pair.last_integrity, &mem.last_integrity) {
                mem.last_integrity = disk_pair.last_integrity.clone();
                mem.last_integrity_ok = disk_pair.last_integrity_ok;
                mem.last_integrity_message = disk_pair.last_integrity_message.clone();
            }
        }
    }
}

fn newer(disk: &Option<String>, memory: &Option<String>) -> bool {
    match (disk, memory) {
        (Some(d), Some(m)) => d > m,
        (Some(_), None) => true,
        _ => false,
    }
}

impl AppState {

    pub fn pair_mut(&mut self, id: &str) -> &mut PairState {
        self.pairs.entry(id.to_string()).or_default()
    }

    pub fn scheduler_tick(&self) -> Option<NaiveDateTime> {
        self.last_scheduler_tick
            .as_ref()
            .and_then(|s| NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S").ok())
    }

    pub fn set_scheduler_tick(&mut self, dt: NaiveDateTime) {
        self.last_scheduler_tick = Some(dt.format("%Y-%m-%dT%H:%M:%S").to_string());
    }

    pub fn mark_backup(&mut self, id: &str, ok: bool) {
        let p = self.pair_mut(id);
        p.last_backup = Some(now_local().format("%Y-%m-%dT%H:%M:%S").to_string());
        p.last_backup_ok = Some(ok);
    }

    pub fn record_backup_run(&mut self, id: &str, stamp: &str, summary: &str, duration_secs: u64) {
        let p = self.pair_mut(id);
        p.last_backup_stamp = Some(stamp.to_string());
        p.last_backup_summary = Some(summary.to_string());
        p.last_backup_duration_secs = Some(duration_secs);
    }

    pub fn mark_integrity(&mut self, id: &str, ok: bool) {
        let p = self.pair_mut(id);
        p.last_integrity = Some(now_local().format("%Y-%m-%dT%H:%M:%S").to_string());
        p.last_integrity_ok = Some(ok);
    }

    pub fn record_integrity_message(&mut self, id: &str, message: &str) {
        self.pair_mut(id).last_integrity_message = Some(message.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::NamedTempFile;

    #[test]
    fn merge_keeps_disk_stats_when_memory_has_none() {
        let file = NamedTempFile::new().unwrap();
        let mut disk = AppState::default();
        disk.pair_mut("sync").stats = Some(PairStats {
            unique_total: Some(42),
            measured_at: Some("2026-12-22T12:00:00".into()),
            ..PairStats::default()
        });
        disk.pair_mut("sync").last_backup = Some("2026-12-22T10:30:43".into());
        disk.pair_mut("sync").last_backup_ok = Some(true);
        disk.save(file.path()).unwrap();

        let mut memory = AppState::default();
        memory.pair_mut("sync").last_backup = Some("2026-12-17T13:38:44".into());
        memory.pair_mut("sync").last_backup_ok = Some(false);
        memory.merge_from_disk(file.path());

        let pair = memory.pairs.get("sync").unwrap();
        assert_eq!(pair.stats.as_ref().unwrap().unique_total, Some(42));
        assert_eq!(pair.last_backup.as_deref(), Some("2026-12-22T10:30:43"));
        assert_eq!(pair.last_backup_ok, Some(true));
    }
}
