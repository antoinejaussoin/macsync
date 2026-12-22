use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::retention::list_snapshots;
use crate::state::{PairStats, SnapshotStat};
use crate::walk::{list_dir, stat_path, walk_tree, EntryMeta};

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
/// Source folder size is not computed here.
pub fn measure_pair(
    dest: &Path,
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

    if missing.is_empty() {
        stats.measured_at = Some(now_stamp());
        stats.error = None;
        recompute_total(&mut stats, &oldest_first);
        return Ok(MeasureResult { stats });
    }

    for (idx, name) in missing.iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            return Err("measure cancelled".into());
        }
        let unique = measure_one_snapshot(
            dest,
            name,
            &oldest_first,
            cancel,
            |n| {
                on_progress(MeasureProgress {
                    snapshot: name.clone(),
                    files_visited: n,
                    snapshots_done: idx,
                    snapshots_total: missing.len(),
                });
            },
        )?;
        stats.snapshots.insert(name.clone(), unique);
        checkpoint_stats(&mut stats, &oldest_first, &mut on_checkpoint);
    }

    stats.measured_stamps = oldest_first.clone();
    stats.measured_at = Some(now_stamp());
    stats.error = None;
    recompute_total(&mut stats, &oldest_first);
    Ok(MeasureResult { stats })
}

/// Measure only `stamp`, comparing against the previous snapshot when one exists.
pub fn measure_new_snapshot(
    dest: &Path,
    stamp: &str,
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

    if stats.snapshots.contains_key(stamp) {
        stats.measured_at = Some(now_stamp());
        stats.error = None;
        recompute_total(&mut stats, &oldest_first);
        return Ok(MeasureResult { stats });
    }
    if !oldest_first.iter().any(|name| name == stamp) {
        return Err(format!("snapshot {stamp} is missing"));
    }

    let unique = measure_one_snapshot(dest, stamp, &oldest_first, cancel, |n| {
        on_progress(MeasureProgress {
            snapshot: stamp.to_string(),
            files_visited: n,
            snapshots_done: 0,
            snapshots_total: 1,
        });
    })?;
    stats.snapshots.insert(stamp.to_string(), unique);
    checkpoint_stats(&mut stats, &oldest_first, &mut on_checkpoint);
    Ok(MeasureResult { stats })
}

/// Allocated size of a local source tree. Hard-linked inodes count once.
pub fn measure_source(
    source: &Path,
    cancel: &Arc<AtomicBool>,
    mut on_progress: impl FnMut(MeasureProgress),
) -> Result<u64, String> {
    walk_unique_tree(source, cancel, |n| {
        on_progress(MeasureProgress {
            snapshot: "source".into(),
            files_visited: n,
            snapshots_done: 0,
            snapshots_total: 1,
        });
    })
}

fn measure_one_snapshot(
    dest: &Path,
    name: &str,
    oldest_first: &[String],
    cancel: &Arc<AtomicBool>,
    on_files: impl FnMut(u64),
) -> Result<SnapshotStat, String> {
    let snap_path = dest.join(name);
    if let Some(prev_name) = previous_stamp(name, oldest_first) {
        unique_vs_previous(&snap_path, &dest.join(prev_name), cancel, on_files)
    } else {
        let mut seen = HashSet::new();
        unique_first_seen(&snap_path, &mut seen, cancel, on_files)
    }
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
    walk_tree(root, cancel, &mut |_rel, meta| {
        files += 1;
        if files % 256 == 0 {
            on_files(files);
        }
        let key = (meta.dev, meta.ino);
        if seen.insert(key) {
            unique_bytes = unique_bytes.saturating_add(meta.allocated);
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
    compare_tree(snap, prev, Path::new(""), cancel, &mut |meta, linked| {
        files += 1;
        if files % 256 == 0 {
            on_files(files);
        }
        if !linked {
            unique_bytes = unique_bytes.saturating_add(meta.allocated);
        }
        Ok(())
    })?;
    on_files(files);
    Ok(SnapshotStat {
        unique_bytes,
        files,
    })
}

fn compare_tree(
    snap: &Path,
    prev: &Path,
    rel: &Path,
    cancel: &Arc<AtomicBool>,
    visit: &mut dyn FnMut(&EntryMeta, bool) -> Result<(), String>,
) -> Result<(), String> {
    if cancel.load(Ordering::SeqCst) {
        return Err("measure cancelled".into());
    }
    let snap_path = if rel.as_os_str().is_empty() {
        snap.to_path_buf()
    } else {
        snap.join(rel)
    };
    let prev_path = if rel.as_os_str().is_empty() {
        prev.to_path_buf()
    } else {
        prev.join(rel)
    };
    let meta = stat_path(&snap_path)?;
    let linked = stat_path(&prev_path)
        .ok()
        .map(|p| p.dev == meta.dev && p.ino == meta.ino)
        .unwrap_or(false);
    visit(&meta, linked)?;
    if !meta.is_dir {
        return Ok(());
    }
    let prev_children: HashMap<String, EntryMeta> = list_dir(&prev_path)
        .unwrap_or_default()
        .into_iter()
        .map(|e| (e.name, e.meta))
        .collect();
    for child in list_dir(&snap_path)? {
        if cancel.load(Ordering::SeqCst) {
            return Err("measure cancelled".into());
        }
        let child_rel = if rel.as_os_str().is_empty() {
            std::path::PathBuf::from(&child.name)
        } else {
            rel.join(&child.name)
        };
        let child_linked = prev_children
            .get(&child.name)
            .map(|p| p.dev == child.meta.dev && p.ino == child.meta.ino)
            .unwrap_or(false);
        visit(&child.meta, child_linked)?;
        if child.meta.is_dir {
            compare_listed(snap, prev, &child_rel, cancel, visit)?;
        }
    }
    Ok(())
}

fn compare_listed(
    snap: &Path,
    prev: &Path,
    rel: &Path,
    cancel: &Arc<AtomicBool>,
    visit: &mut dyn FnMut(&EntryMeta, bool) -> Result<(), String>,
) -> Result<(), String> {
    if cancel.load(Ordering::SeqCst) {
        return Err("measure cancelled".into());
    }
    let snap_path = snap.join(rel);
    let prev_path = prev.join(rel);
    let prev_children: HashMap<String, EntryMeta> = list_dir(&prev_path)
        .unwrap_or_default()
        .into_iter()
        .map(|e| (e.name, e.meta))
        .collect();
    for child in list_dir(&snap_path)? {
        if cancel.load(Ordering::SeqCst) {
            return Err("measure cancelled".into());
        }
        let child_rel = rel.join(&child.name);
        let child_linked = prev_children
            .get(&child.name)
            .map(|p| p.dev == child.meta.dev && p.ino == child.meta.ino)
            .unwrap_or(false);
        visit(&child.meta, child_linked)?;
        if child.meta.is_dir {
            compare_listed(snap, prev, &child_rel, cancel, visit)?;
        }
    }
    Ok(())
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
    use std::fs;
    use std::io::Write;
    use std::path::PathBuf;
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
        let result = measure_pair(dest, None, &cancel, |_| {}, |_| {}).unwrap();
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
        let first = measure_pair(dest, None, &cancel, |_| {}, |_| {}).unwrap();
        let cached_a = first.stats.snapshots["2024-01-01T000000"].unique_bytes;
        let cached_b = first.stats.snapshots["2024-01-02T000000"].unique_bytes;

        let c = stamp_dir(dest, "2024-01-03T000000");
        fs::hard_link(a.join("big.bin"), c.join("big.bin")).unwrap();

        let second = measure_pair(dest, Some(&first.stats), &cancel, |_| {}, |_| {}).unwrap();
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
        let first = measure_pair(dest, None, &cancel, |_| {}, |_| {}).unwrap();

        let c = stamp_dir(dest, "2024-01-03T000000");
        fs::hard_link(a.join("big.bin"), c.join("big.bin")).unwrap();
        let d = stamp_dir(dest, "2024-01-04T000000");
        fs::hard_link(a.join("big.bin"), d.join("big.bin")).unwrap();

        let mut walked = Vec::new();
        let second = measure_pair(
            dest,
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
        let measured = measure_pair(dest, None, &cancel, |_| {}, |_| {}).unwrap();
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
        let result = measure_pair(dest, None, &cancel, |_| {}, |_| {}).unwrap();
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

    #[test]
    fn measure_new_snapshot_only_walks_the_latest() {
        let tmp = TempDir::new().unwrap();
        let dest = tmp.path();
        let a = stamp_dir(dest, "2024-01-01T000000");
        write_file(&a.join("big.bin"), 4_000_000);
        let b = stamp_dir(dest, "2024-01-02T000000");
        fs::hard_link(a.join("big.bin"), b.join("big.bin")).unwrap();

        let cancel = Arc::new(AtomicBool::new(false));
        let mut walked = Vec::new();
        let result = measure_new_snapshot(
            dest,
            "2024-01-02T000000",
            None,
            &cancel,
            |p| {
                if !walked.iter().any(|s| s == &p.snapshot) {
                    walked.push(p.snapshot);
                }
            },
            |_| {},
        )
        .unwrap();
        assert_eq!(walked, vec!["2024-01-02T000000".to_string()]);
        assert!(!result.stats.snapshots.contains_key("2024-01-01T000000"));
        assert!(result.stats.snapshots.contains_key("2024-01-02T000000"));
        assert!(result.stats.unique_total_partial);
        assert!(result.stats.snapshots["2024-01-02T000000"].unique_bytes < 1_000_000);
    }

    #[test]
    fn measure_source_counts_hard_links_once() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path();
        write_file(&src.join("a.bin"), 8_000);
        fs::hard_link(src.join("a.bin"), src.join("b.bin")).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let bytes = measure_source(src, &cancel, |_| {}).unwrap();
        assert!(bytes >= 8_000);
        assert!(bytes < 16_000);
    }
}
