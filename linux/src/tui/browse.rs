use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    /// Same inode as the previous snapshot at this path.
    Linked,
    /// New path, or a different inode than the previous snapshot.
    New,
    /// Folder that exists in both snapshots and contains at least one new file.
    Mixed,
}

#[derive(Debug, Clone)]
pub struct BrowseEntry {
    pub name: String,
    pub is_dir: bool,
    pub kind: EntryKind,
    pub full_bytes: Option<u64>,
    pub new_bytes: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowseFilter {
    All,
    Modified,
}

pub fn previous_snapshot(snaps_newest_first: &[String], selected: usize) -> Option<String> {
    snaps_newest_first.get(selected + 1).cloned()
}

pub fn list_level(
    snap_root: &Path,
    prev_root: Option<&Path>,
    rel: &Path,
) -> Result<Vec<BrowseEntry>, String> {
    let dir = snap_root.join(rel);
    let mut entries = Vec::new();
    let read = fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in read {
        let entry = entry.map_err(|e| format!("{}: {e}", dir.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let meta = fs::symlink_metadata(entry.path())
            .map_err(|e| format!("{}: {e}", entry.path().display()))?;
        let child_rel = if rel.as_os_str().is_empty() {
            PathBuf::from(&name)
        } else {
            rel.join(&name)
        };
        let is_dir = meta.is_dir();
        let kind = classify(&child_rel, &meta, prev_root);
        let (full_bytes, new_bytes) = if is_dir {
            (None, None)
        } else {
            let full = allocated_bytes(&meta);
            let new = if kind == EntryKind::New { full } else { 0 };
            (Some(full), Some(new))
        };
        entries.push(BrowseEntry {
            name,
            is_dir,
            kind,
            full_bytes,
            new_bytes,
        });
    }
    entries.sort_by(|a, b| match (a.is_dir, b.is_dir) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
    });
    Ok(entries)
}

pub fn size_folder(
    snap_root: &Path,
    prev_root: Option<&Path>,
    rel: &Path,
    cancel: &Arc<AtomicBool>,
    mut on_files: impl FnMut(u64),
) -> Result<(u64, u64, EntryKind), String> {
    let mut seen = HashSet::new();
    let mut full = 0u64;
    let mut new = 0u64;
    let mut files = 0u64;
    let mut any_new = false;
    walk(snap_root, prev_root, rel, cancel, &mut |child_rel, meta| {
        files += 1;
        if files % 256 == 0 {
            on_files(files);
        }
        let key = (meta.dev(), meta.ino());
        let bytes = allocated_bytes(meta);
        if seen.insert(key) {
            full = full.saturating_add(bytes);
        }
        // Directories are never hard-linked across snapshots, so inode equality
        // would mark every folder as changed. A folder is unchanged when the
        // same path existed in the previous snapshot.
        if !is_unchanged(child_rel, meta, prev_root) {
            any_new = true;
            if !meta.is_dir()
                || prev_root
                    .map(|p| !path_exists(p, child_rel))
                    .unwrap_or(true)
            {
                new = new.saturating_add(bytes);
            }
        }
        Ok(())
    })?;
    on_files(files);
    let kind = if prev_root
        .map(|p| !path_exists(p, rel))
        .unwrap_or(true)
    {
        EntryKind::New
    } else if any_new {
        EntryKind::Mixed
    } else {
        EntryKind::Linked
    };
    Ok((full, new, kind))
}

fn classify(rel: &Path, meta: &fs::Metadata, prev_root: Option<&Path>) -> EntryKind {
    if is_unchanged(rel, meta, prev_root) {
        EntryKind::Linked
    } else {
        EntryKind::New
    }
}

fn is_unchanged(rel: &Path, meta: &fs::Metadata, prev_root: Option<&Path>) -> bool {
    if meta.is_dir() {
        return prev_root
            .and_then(|prev| fs::symlink_metadata(prev.join(rel)).ok())
            .map(|prev_meta| prev_meta.is_dir())
            .unwrap_or(false);
    }
    is_linked(rel, meta, prev_root)
}

fn path_exists(root: &Path, rel: &Path) -> bool {
    fs::symlink_metadata(root.join(rel)).is_ok()
}

fn is_linked(rel: &Path, meta: &fs::Metadata, prev_root: Option<&Path>) -> bool {
    let Some(prev) = prev_root else {
        return false;
    };
    fs::symlink_metadata(prev.join(rel))
        .ok()
        .map(|p| p.dev() == meta.dev() && p.ino() == meta.ino())
        .unwrap_or(false)
}

fn allocated_bytes(meta: &fs::Metadata) -> u64 {
    meta.blocks().saturating_mul(512)
}

fn walk(
    snap_root: &Path,
    prev_root: Option<&Path>,
    rel: &Path,
    cancel: &Arc<AtomicBool>,
    visit: &mut dyn FnMut(&Path, &fs::Metadata) -> Result<(), String>,
) -> Result<(), String> {
    if cancel.load(Ordering::SeqCst) {
        return Err("browse cancelled".into());
    }
    let path = snap_root.join(rel);
    let meta = fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    visit(rel, &meta)?;
    if !meta.is_dir() {
        return Ok(());
    }
    let entries = match fs::read_dir(&path) {
        Ok(e) => e,
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    for entry in entries {
        let entry = entry.map_err(|e| format!("{}: {e}", path.display()))?;
        let name = entry.file_name();
        let child = if rel.as_os_str().is_empty() {
            PathBuf::from(&name)
        } else {
            rel.join(&name)
        };
        walk(snap_root, prev_root, &child, cancel, visit)?;
    }
    let _ = prev_root;
    Ok(())
}

pub fn visible_entries(entries: &[BrowseEntry], filter: BrowseFilter) -> Vec<usize> {
    entries
        .iter()
        .enumerate()
        .filter(|(_, e)| match filter {
            BrowseFilter::All => true,
            BrowseFilter::Modified => match e.kind {
                EntryKind::New | EntryKind::Mixed => true,
                EntryKind::Linked => e.is_dir && e.new_bytes.is_none(),
            },
        })
        .map(|(i, _)| i)
        .collect()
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
        f.write_all(&vec![3u8; bytes]).unwrap();
    }

    #[test]
    fn classifies_hard_link_and_new_file() {
        let tmp = TempDir::new().unwrap();
        let prev = tmp.path().join("prev");
        let snap = tmp.path().join("snap");
        write_file(&prev.join("keep.bin"), 1000);
        fs::create_dir_all(&snap).unwrap();
        fs::hard_link(prev.join("keep.bin"), snap.join("keep.bin")).unwrap();
        write_file(&snap.join("new.bin"), 2000);

        let entries = list_level(&snap, Some(&prev), Path::new("")).unwrap();
        let keep = entries.iter().find(|e| e.name == "keep.bin").unwrap();
        let new = entries.iter().find(|e| e.name == "new.bin").unwrap();
        assert_eq!(keep.kind, EntryKind::Linked);
        assert_eq!(keep.new_bytes, Some(0));
        assert_eq!(new.kind, EntryKind::New);
        assert!(new.new_bytes.unwrap() > 0);
    }

    #[test]
    fn folder_reports_full_and_new_size() {
        let tmp = TempDir::new().unwrap();
        let prev = tmp.path().join("prev");
        let snap = tmp.path().join("snap");
        write_file(&prev.join("docs/keep.bin"), 4000);
        fs::create_dir_all(snap.join("docs")).unwrap();
        fs::hard_link(prev.join("docs/keep.bin"), snap.join("docs/keep.bin")).unwrap();
        write_file(&snap.join("docs/new.bin"), 8000);

        let cancel = Arc::new(AtomicBool::new(false));
        let (full, new, kind) =
            size_folder(&snap, Some(&prev), Path::new("docs"), &cancel, |_| {}).unwrap();
        assert!(full >= 12000);
        assert!(new >= 8000);
        assert!(new < full);
        assert_eq!(kind, EntryKind::Mixed);
    }

    #[test]
    fn unchanged_and_empty_folders_are_not_marked_changed() {
        let tmp = TempDir::new().unwrap();
        let prev = tmp.path().join("prev");
        let snap = tmp.path().join("snap");
        write_file(&prev.join("docs/keep.bin"), 4000);
        fs::create_dir_all(prev.join("empty")).unwrap();
        fs::create_dir_all(snap.join("docs")).unwrap();
        fs::create_dir_all(snap.join("empty")).unwrap();
        fs::hard_link(prev.join("docs/keep.bin"), snap.join("docs/keep.bin")).unwrap();

        let cancel = Arc::new(AtomicBool::new(false));
        let (_, new_docs, docs_kind) =
            size_folder(&snap, Some(&prev), Path::new("docs"), &cancel, |_| {}).unwrap();
        let (_, new_empty, empty_kind) =
            size_folder(&snap, Some(&prev), Path::new("empty"), &cancel, |_| {}).unwrap();
        assert_eq!(docs_kind, EntryKind::Linked);
        assert_eq!(new_docs, 0);
        assert_eq!(empty_kind, EntryKind::Linked);
        assert_eq!(new_empty, 0);
    }
}
