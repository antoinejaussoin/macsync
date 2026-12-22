use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::retention::list_snapshots;
use crate::state::{PairStats, SnapshotStat};

#[derive(Debug, Clone)]
pub struct MeasureProgress {
    pub snapshot: String,
    pub files_visited: u64,
    pub snapshots_done: usize,
    pub snapshots_total: usize,
}

#[derive(Debug, Clone)]
pub struct MeasureResult {
    pub stats: PairStats,
}

/// Oldest-to-newest unique size walk. Hard-linked inodes count once, on first appearance.
/// `on_checkpoint` is called after each finished snapshot so a cancel can keep that work.
pub fn measure_pair(
    dest: &Path,
    source: Option<&Path>,
    previous: Option<&PairStats>,
    cancel: &Arc<AtomicBool>,
    mut on_progress: impl FnMut(MeasureProgress),
    mut on_checkpoint: impl FnMut(&PairStats),
) -> Result<MeasureResult, String> {
    let snapshots = list_snapshots(dest).map_err(|e| format!("list snapshots: {e}"))?;
    let mut oldest_first: Vec<String> = snapshots.iter().map(|(n, _)| n.clone()).collect();
    oldest_first.reverse();

    let mut stats = previous.cloned().unwrap_or_default();
    reconcile_cache(&mut stats, &oldest_first);

    let missing: Vec<String> = oldest_first
        .iter()
        .filter(|name| !stats.snapshots.contains_key(*name))
        .cloned()
        .collect();

    // A cached oldest prefix can resume: later missing snapshots only need the
    // previous stamp, which is either already cached or measured earlier in this run.
    let cached_prefix = oldest_first
        .iter()
        .take_while(|name| stats.snapshots.contains_key(*name))
        .count();
    let can_increment = !missing.is_empty()
        && cached_prefix > 0
        && cached_prefix + missing.len() == oldest_first.len();

    if missing.is_empty() {
        // Everything already cached and still valid.
        if let Some(src) = source {
            if stats.source_bytes.is_none() {
                stats.source_bytes = Some(walk_unique_tree(src, cancel, |n| {
                    on_progress(MeasureProgress {
                        snapshot: "source".into(),
                        files_visited: n,
                        snapshots_done: oldest_first.len(),
                        snapshots_total: oldest_first.len(),
                    });
                })?);
            }
        }
        stats.measured_at = Some(now_stamp());
        stats.error = None;
        recompute_total(&mut stats, &oldest_first);
        return Ok(MeasureResult { stats });
    }

    if can_increment {
        for (idx, name) in missing.iter().enumerate() {
            if cancel.load(Ordering::SeqCst) {
                return Err("measure cancelled".into());
            }
            let prev = previous_stamp(name, &oldest_first);
            let snap_path = dest.join(name);
            let unique = if let Some(prev_name) = prev {
                unique_vs_previous(&snap_path, &dest.join(prev_name), cancel, |n| {
                    on_progress(MeasureProgress {
                        snapshot: name.clone(),
                        files_visited: n,
                        snapshots_done: idx,
                        snapshots_total: missing.len(),
                    });
                })?
            } else {
                let mut seen = HashSet::new();
                unique_first_seen(&snap_path, &mut seen, cancel, |n| {
                    on_progress(MeasureProgress {
                        snapshot: name.clone(),
                        files_visited: n,
                        snapshots_done: idx,
                        snapshots_total: missing.len(),
                    });
                })?
            };
            stats.snapshots.insert(name.clone(), unique);
            checkpoint_stats(&mut stats, &oldest_first, &mut on_checkpoint);
        }
    } else {
        stats.snapshots.clear();
        let mut seen: HashSet<(u64, u64)> = HashSet::new();
        for (idx, name) in oldest_first.iter().enumerate() {
            if cancel.load(Ordering::SeqCst) {
                return Err("measure cancelled".into());
            }
            let unique = unique_first_seen(&dest.join(name), &mut seen, cancel, |n| {
                on_progress(MeasureProgress {
                    snapshot: name.clone(),
                    files_visited: n,
                    snapshots_done: idx,
                    snapshots_total: oldest_first.len(),
                });
            })?;
            stats.snapshots.insert(name.clone(), unique);
            checkpoint_stats(&mut stats, &oldest_first, &mut on_checkpoint);
        }
    }

    if let Some(src) = source {
        stats.source_bytes = Some(walk_unique_tree(src, cancel, |n| {
            on_progress(MeasureProgress {
                snapshot: "source".into(),
                files_visited: n,
                snapshots_done: oldest_first.len(),
                snapshots_total: oldest_first.len(),
            });
        })?);
    }

    stats.measured_stamps = oldest_first.clone();
    stats.measured_at = Some(now_stamp());
    stats.error = None;
    recompute_total(&mut stats, &oldest_first);
    Ok(MeasureResult { stats })
}

fn checkpoint_stats(
    stats: &mut PairStats,
    oldest_first: &[String],
    on_checkpoint: &mut impl FnMut(&PairStats),
) {
    stats.measured_stamps = oldest_first
        .iter()
        .filter(|s| stats.snapshots.contains_key(*s))
        .cloned()
        .collect();
    stats.measured_at = Some(now_stamp());
    stats.error = None;
    recompute_total(stats, oldest_first);
    on_checkpoint(stats);
}

fn previous_stamp<'a>(name: &str, oldest_first: &'a [String]) -> Option<&'a str> {
    let idx = oldest_first.iter().position(|s| s == name)?;
    if idx == 0 {
        None
    } else {
        Some(oldest_first[idx - 1].as_str())
    }
}

/// Drop deleted stamps. If an older snapshot disappeared, newer unique sizes are invalid.
pub fn reconcile_cache(stats: &mut PairStats, oldest_first: &[String]) {
    let current: HashSet<&str> = oldest_first.iter().map(|s| s.as_str()).collect();
    let deleted: Vec<String> = stats
        .measured_stamps
        .iter()
        .chain(stats.snapshots.keys())
        .filter(|s| !current.contains(s.as_str()))
        .cloned()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    stats.snapshots.retain(|k, _| current.contains(k.as_str()));

    if let Some(cut) = deleted.iter().min() {
        stats.snapshots.retain(|stamp, _| stamp < cut);
    }

    stats.measured_stamps = oldest_first
        .iter()
        .filter(|s| stats.snapshots.contains_key(*s))
        .cloned()
        .collect();
    recompute_total(stats, oldest_first);
}

fn recompute_total(stats: &mut PairStats, oldest_first: &[String]) {
    let mut total = 0u64;
    let mut complete = !oldest_first.is_empty() || stats.snapshots.is_empty();
    if oldest_first.is_empty() {
        stats.unique_total = Some(0);
        stats.unique_total_partial = false;
        return;
    }
    for name in oldest_first {
        match stats.snapshots.get(name) {
            Some(s) => total = total.saturating_add(s.unique_bytes),
            None => complete = false,
        }
    }
    if stats.snapshots.is_empty() {
        stats.unique_total = None;
        stats.unique_total_partial = false;
    } else {
        stats.unique_total = Some(total);
        stats.unique_total_partial = !complete;
    }
}

fn unique_first_seen(
    root: &Path,
    seen: &mut HashSet<(u64, u64)>,
    cancel: &Arc<AtomicBool>,
    mut on_files: impl FnMut(u64),
) -> Result<SnapshotStat, String> {
    let mut unique_bytes = 0u64;
    let mut files = 0u64;
    walk_entries(root, cancel, &mut |meta| {
        files += 1;
        if files % 256 == 0 {
            on_files(files);
        }
        let key = (meta.dev(), meta.ino());
        if seen.insert(key) {
            unique_bytes = unique_bytes.saturating_add(allocated_bytes(meta));
        }
        Ok(())
    })?;
    on_files(files);
    Ok(SnapshotStat {
        unique_bytes,
        files,
    })
}

fn unique_vs_previous(
    snap: &Path,
    prev: &Path,
    cancel: &Arc<AtomicBool>,
    mut on_files: impl FnMut(u64),
) -> Result<SnapshotStat, String> {
    let mut unique_bytes = 0u64;
    let mut files = 0u64;
    walk_with_rel(snap, Path::new(""), cancel, &mut |rel, meta| {
        files += 1;
        if files % 256 == 0 {
            on_files(files);
        }
        let prev_path = prev.join(rel);
        let linked = fs::symlink_metadata(&prev_path)
            .ok()
            .map(|p| p.dev() == meta.dev() && p.ino() == meta.ino())
            .unwrap_or(false);
        if !linked {
            unique_bytes = unique_bytes.saturating_add(allocated_bytes(meta));
        }
        Ok(())
    })?;
    on_files(files);
    Ok(SnapshotStat {
        unique_bytes,
        files,
    })
}

fn walk_unique_tree(
    root: &Path,
    cancel: &Arc<AtomicBool>,
    mut on_files: impl FnMut(u64),
) -> Result<u64, String> {
    let mut seen = HashSet::new();
    let stat = unique_first_seen(root, &mut seen, cancel, |n| on_files(n))?;
    Ok(stat.unique_bytes)
}

fn allocated_bytes(meta: &fs::Metadata) -> u64 {
    meta.blocks().saturating_mul(512)
}

fn walk_entries(
    root: &Path,
    cancel: &Arc<AtomicBool>,
    visit: &mut dyn FnMut(&fs::Metadata) -> Result<(), String>,
) -> Result<(), String> {
    walk_with_rel(root, Path::new(""), cancel, &mut |_rel, meta| visit(meta))
}

fn walk_with_rel(
    root: &Path,
    rel: &Path,
    cancel: &Arc<AtomicBool>,
    visit: &mut dyn FnMut(&Path, &fs::Metadata) -> Result<(), String>,
) -> Result<(), String> {
    if cancel.load(Ordering::SeqCst) {
        return Err("measure cancelled".into());
    }
    let meta = fs::symlink_metadata(root).map_err(|e| format!("{}: {e}", root.display()))?;
    visit(rel, &meta)?;
    if !meta.is_dir() {
        return Ok(());
    }
    let entries = match fs::read_dir(root) {
        Ok(e) => e,
        Err(e) => return Err(format!("{}: {e}", root.display())),
    };
    for entry in entries {
        let entry = entry.map_err(|e| format!("{}: {e}", root.display()))?;
        let name = entry.file_name();
        let child_rel = if rel.as_os_str().is_empty() {
            PathBuf::from(&name)
        } else {
            rel.join(&name)
        };
        walk_with_rel(&entry.path(), &child_rel, cancel, visit)?;
    }
    Ok(())
}

fn now_stamp() -> String {
    crate::schedule::now_local()
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string()
}

pub fn cached_pair_total(stats: &PairStats, oldest_first: &[String]) -> (Option<u64>, bool) {
    let mut copy = stats.clone();
    recompute_total(&mut copy, oldest_first);
    (copy.unique_total, copy.unique_total_partial)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    fn write_file(path: &Path, bytes: usize) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut f = fs::File::create(path).unwrap();
        f.write_all(&vec![7u8; bytes]).unwrap();
    }

    fn stamp_dir(root: &Path, name: &str) -> PathBuf {
        let p = root.join(name);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn hard_link_counts_once_on_first_snapshot() {
        let tmp = TempDir::new().unwrap();
        let dest = tmp.path();
        let a = stamp_dir(dest, "2024-01-01T000000");
        write_file(&a.join("big.bin"), 4_000_000);
        let b = stamp_dir(dest, "2024-01-02T000000");
        fs::hard_link(a.join("big.bin"), b.join("big.bin")).unwrap();

        let cancel = Arc::new(AtomicBool::new(false));
        let result = measure_pair(dest, None, None, &cancel, |_| {}, |_| {}).unwrap();
        let first = result.stats.snapshots.get("2024-01-01T000000").unwrap();
        let second = result.stats.snapshots.get("2024-01-02T000000").unwrap();
        assert!(first.unique_bytes >= 4_000_000);
        assert!(
            second.unique_bytes < first.unique_bytes / 2,
            "second snapshot unique {} vs first {}",
            second.unique_bytes,
            first.unique_bytes
        );
        let total = result.stats.unique_total.unwrap();
        assert!(total < first.unique_bytes + 1_000_000);
        assert!(!result.stats.unique_total_partial);
    }

    #[test]
    fn incremental_keeps_older_cache() {
        let tmp = TempDir::new().unwrap();
        let dest = tmp.path();
        let a = stamp_dir(dest, "2024-01-01T000000");
        write_file(&a.join("big.bin"), 4_000_000);
        let b = stamp_dir(dest, "2024-01-02T000000");
        fs::hard_link(a.join("big.bin"), b.join("big.bin")).unwrap();

        let cancel = Arc::new(AtomicBool::new(false));
        let first = measure_pair(dest, None, None, &cancel, |_| {}, |_| {}).unwrap();
        let cached_a = first.stats.snapshots["2024-01-01T000000"].unique_bytes;
        let cached_b = first.stats.snapshots["2024-01-02T000000"].unique_bytes;

        let c = stamp_dir(dest, "2024-01-03T000000");
        fs::hard_link(a.join("big.bin"), c.join("big.bin")).unwrap();

        let second = measure_pair(dest, None, Some(&first.stats), &cancel, |_| {}, |_| {}).unwrap();
        assert_eq!(
            second.stats.snapshots["2024-01-01T000000"].unique_bytes,
            cached_a
        );
        assert_eq!(
            second.stats.snapshots["2024-01-02T000000"].unique_bytes,
            cached_b
        );
        assert!(second.stats.snapshots.contains_key("2024-01-03T000000"));
    }

    #[test]
    fn incremental_measures_several_new_snapshots() {
        let tmp = TempDir::new().unwrap();
        let dest = tmp.path();
        let a = stamp_dir(dest, "2024-01-01T000000");
        write_file(&a.join("big.bin"), 4_000_000);
        let b = stamp_dir(dest, "2024-01-02T000000");
        fs::hard_link(a.join("big.bin"), b.join("big.bin")).unwrap();

        let cancel = Arc::new(AtomicBool::new(false));
        let first = measure_pair(dest, None, None, &cancel, |_| {}, |_| {}).unwrap();

        let c = stamp_dir(dest, "2024-01-03T000000");
        fs::hard_link(a.join("big.bin"), c.join("big.bin")).unwrap();
        let d = stamp_dir(dest, "2024-01-04T000000");
        fs::hard_link(a.join("big.bin"), d.join("big.bin")).unwrap();

        let mut walked = Vec::new();
        let second = measure_pair(
            dest,
            None,
            Some(&first.stats),
            &cancel,
            |p| {
                if !walked.iter().any(|s| s == &p.snapshot) {
                    walked.push(p.snapshot);
                }
            },
            |_| {},
        )
        .unwrap();
        assert_eq!(
            walked,
            vec![
                "2024-01-03T000000".to_string(),
                "2024-01-04T000000".to_string()
            ]
        );
        assert_eq!(
            second.stats.snapshots["2024-01-01T000000"].unique_bytes,
            first.stats.snapshots["2024-01-01T000000"].unique_bytes
        );
        assert!(second.stats.snapshots.contains_key("2024-01-04T000000"));
    }

    #[test]
    fn deleting_oldest_invalidates_newer() {
        let tmp = TempDir::new().unwrap();
        let dest = tmp.path();
        let a = stamp_dir(dest, "2024-01-01T000000");
        write_file(&a.join("big.bin"), 100_000);
        let b = stamp_dir(dest, "2024-01-02T000000");
        fs::hard_link(a.join("big.bin"), b.join("big.bin")).unwrap();

        let cancel = Arc::new(AtomicBool::new(false));
        let measured = measure_pair(dest, None, None, &cancel, |_| {}, |_| {}).unwrap();
        fs::remove_dir_all(&a).unwrap();

        let mut stats = measured.stats;
        reconcile_cache(&mut stats, &["2024-01-02T000000".into()]);
        assert!(!stats.snapshots.contains_key("2024-01-01T000000"));
        assert!(
            !stats.snapshots.contains_key("2024-01-02T000000"),
            "newer unique size must be invalidated after oldest snapshot is deleted"
        );
    }

    #[test]
    fn inprogress_dirs_are_ignored() {
        let tmp = TempDir::new().unwrap();
        let dest = tmp.path();
        let a = stamp_dir(dest, "2024-01-01T000000");
        write_file(&a.join("f.bin"), 1000);
        let pending = dest.join(".inprogress-2024-01-02T000000");
        fs::create_dir_all(&pending).unwrap();
        write_file(&pending.join("f.bin"), 9_000_000);

        let cancel = Arc::new(AtomicBool::new(false));
        let result = measure_pair(dest, None, None, &cancel, |_| {}, |_| {}).unwrap();
        assert_eq!(result.stats.snapshots.len(), 1);
        assert!(result.stats.snapshots.contains_key("2024-01-01T000000"));
        assert!(!result
            .stats
            .snapshots
            .contains_key(".inprogress-2024-01-02T000000"));
    }

    #[test]
    fn cancel_keeps_finished_snapshot_checkpoints() {
        let tmp = TempDir::new().unwrap();
        let dest = tmp.path();
        let a = stamp_dir(dest, "2024-01-01T000000");
        write_file(&a.join("a.bin"), 8_000);
        let b = stamp_dir(dest, "2024-01-02T000000");
        fs::hard_link(a.join("a.bin"), b.join("a.bin")).unwrap();
        for i in 0..300 {
            write_file(&b.join(format!("f{i}.bin")), 32);
        }
        let c = stamp_dir(dest, "2024-01-03T000000");
        fs::hard_link(a.join("a.bin"), c.join("a.bin")).unwrap();

        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_flag = cancel.clone();
        let mut saved = PairStats::default();
        let err = measure_pair(
            dest,
            None,
            None,
            &cancel,
            |p| {
                if p.snapshot == "2024-01-02T000000" && p.files_visited >= 256 {
                    cancel_flag.store(true, Ordering::SeqCst);
                }
            },
            |stats| {
                saved = stats.clone();
            },
        )
        .unwrap_err();
        assert_eq!(err, "measure cancelled");
        assert!(saved.snapshots.contains_key("2024-01-01T000000"));
        assert!(!saved.snapshots.contains_key("2024-01-02T000000"));
        assert!(!saved.snapshots.contains_key("2024-01-03T000000"));
        assert!(saved.unique_total_partial);

        let cancel = Arc::new(AtomicBool::new(false));
        let mut walked = Vec::new();
        let resumed = measure_pair(
            dest,
            None,
            Some(&saved),
            &cancel,
            |p| {
                if !walked.iter().any(|s| s == &p.snapshot) {
                    walked.push(p.snapshot);
                }
            },
            |_| {},
        )
        .unwrap();
        assert!(
            !walked.iter().any(|s| s == "2024-01-01T000000"),
            "finished snapshot should not be measured again: {walked:?}"
        );
        assert!(resumed.stats.snapshots.contains_key("2024-01-01T000000"));
        assert!(resumed.stats.snapshots.contains_key("2024-01-02T000000"));
        assert!(resumed.stats.snapshots.contains_key("2024-01-03T000000"));
        assert!(!resumed.stats.unique_total_partial);
        assert_eq!(
            resumed.stats.snapshots["2024-01-01T000000"].unique_bytes,
            saved.snapshots["2024-01-01T000000"].unique_bytes
        );
    }
}
