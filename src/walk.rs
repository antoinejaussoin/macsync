use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct EntryMeta {
    pub is_dir: bool,
    pub dev: u64,
    pub ino: u64,
    pub allocated: u64,
}

#[derive(Debug, Clone)]
pub struct DirEntryMeta {
    pub name: String,
    pub meta: EntryMeta,
}

pub fn stat_path(path: &Path) -> Result<EntryMeta, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(entry_from_fs(&meta))
}

pub fn list_dir(path: &Path) -> Result<Vec<DirEntryMeta>, String> {
    #[cfg(target_os = "macos")]
    {
        match list_dir_bulk(path) {
            Ok(entries) => return Ok(entries),
            Err(_) => {}
        }
    }
    list_dir_lstat(path)
}

pub fn walk_tree(
    root: &Path,
    cancel: &Arc<AtomicBool>,
    visit: &mut dyn FnMut(&Path, &EntryMeta) -> Result<(), String>,
) -> Result<(), String> {
    walk_tree_rel(root, Path::new(""), cancel, visit)
}

fn walk_tree_rel(
    root: &Path,
    rel: &Path,
    cancel: &Arc<AtomicBool>,
    visit: &mut dyn FnMut(&Path, &EntryMeta) -> Result<(), String>,
) -> Result<(), String> {
    if cancel.load(Ordering::SeqCst) {
        return Err("measure cancelled".into());
    }
    let path = if rel.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    };
    let meta = stat_path(&path)?;
    visit(rel, &meta)?;
    if !meta.is_dir {
        return Ok(());
    }
    for child in list_dir(&path)? {
        let child_rel = if rel.as_os_str().is_empty() {
            PathBuf::from(&child.name)
        } else {
            rel.join(&child.name)
        };
        walk_listed(root, &child_rel, child.meta, cancel, visit)?;
    }
    Ok(())
}

fn walk_listed(
    root: &Path,
    rel: &Path,
    meta: EntryMeta,
    cancel: &Arc<AtomicBool>,
    visit: &mut dyn FnMut(&Path, &EntryMeta) -> Result<(), String>,
) -> Result<(), String> {
    if cancel.load(Ordering::SeqCst) {
        return Err("measure cancelled".into());
    }
    visit(rel, &meta)?;
    if !meta.is_dir {
        return Ok(());
    }
    let path = root.join(rel);
    for child in list_dir(&path)? {
        let child_rel = rel.join(&child.name);
        walk_listed(root, &child_rel, child.meta, cancel, visit)?;
    }
    Ok(())
}

fn entry_from_fs(meta: &fs::Metadata) -> EntryMeta {
    use std::os::unix::fs::MetadataExt;
    EntryMeta {
        is_dir: meta.is_dir(),
        dev: meta.dev(),
        ino: meta.ino(),
        allocated: meta.blocks().saturating_mul(512),
    }
}

fn list_dir_lstat(path: &Path) -> Result<Vec<DirEntryMeta>, String> {
    let entries = fs::read_dir(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("{}: {e}", path.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let meta = stat_path(&entry.path())?;
        out.push(DirEntryMeta { name, meta });
    }
    Ok(out)
}

#[cfg(target_os = "macos")]
fn list_dir_bulk(path: &Path) -> Result<Vec<DirEntryMeta>, String> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| format!("{}: path contains NUL", path.display()))?;
    let fd = unsafe { libc::open(c_path.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(format!(
            "{}: {}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }
    let result = list_dir_bulk_fd(fd, path);
    unsafe {
        libc::close(fd);
    }
    result
}

#[cfg(target_os = "macos")]
fn list_dir_bulk_fd(fd: i32, path: &Path) -> Result<Vec<DirEntryMeta>, String> {
    let mut attrs = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_RETURNED_ATTRS
            | libc::ATTR_CMN_NAME
            | libc::ATTR_CMN_DEVID
            | libc::ATTR_CMN_OBJTYPE
            | libc::ATTR_CMN_FILEID,
        volattr: 0,
        dirattr: libc::ATTR_DIR_ALLOCSIZE,
        fileattr: libc::ATTR_FILE_ALLOCSIZE,
        forkattr: 0,
    };
    let mut buf = vec![0u8; 64 * 1024];
    let mut out = Vec::new();
    loop {
        let n = unsafe {
            libc::getattrlistbulk(
                fd,
                &mut attrs as *mut _ as *mut libc::c_void,
                buf.as_mut_ptr() as *mut libc::c_void,
                buf.len(),
                libc::FSOPT_PACK_INVAL_ATTRS as u64,
            )
        };
        if n < 0 {
            return Err(format!(
                "{}: {}",
                path.display(),
                std::io::Error::last_os_error()
            ));
        }
        if n == 0 {
            break;
        }
        let mut offset = 0usize;
        for _ in 0..n {
            let (entry, next) = parse_bulk_entry(&buf, offset)?;
            if entry.name != "." && entry.name != ".." {
                out.push(entry);
            }
            offset = next;
        }
    }
    Ok(out)
}

#[cfg(target_os = "macos")]
fn parse_bulk_entry(buf: &[u8], start: usize) -> Result<(DirEntryMeta, usize), String> {
    let length = read_u32(buf, start)? as usize;
    if length < 8 || start + length > buf.len() {
        return Err("getattrlistbulk: truncated record".into());
    }
    let end = start + length;
    let mut off = start + 4;
    let returned = read_attrset(buf, &mut off)?;

    let mut name = String::new();
    if returned.commonattr & libc::ATTR_CMN_NAME != 0 {
        name = read_name(buf, start, &mut off)?;
    }
    let mut dev = 0u64;
    if returned.commonattr & libc::ATTR_CMN_DEVID != 0 {
        dev = read_i32(buf, &mut off)? as u32 as u64;
    }
    let mut objtype = 0u32;
    if returned.commonattr & libc::ATTR_CMN_OBJTYPE != 0 {
        objtype = read_u32_off(buf, &mut off)?;
    }
    let mut ino = 0u64;
    if returned.commonattr & libc::ATTR_CMN_FILEID != 0 {
        ino = read_u64(buf, &mut off)?;
    }
    let mut dir_alloc = None;
    if returned.dirattr & libc::ATTR_DIR_ALLOCSIZE != 0 {
        dir_alloc = Some(read_i64(buf, &mut off)? as u64);
    }
    let mut file_alloc = None;
    if returned.fileattr & libc::ATTR_FILE_ALLOCSIZE != 0 {
        file_alloc = Some(read_i64(buf, &mut off)? as u64);
    }

    const VDIR: u32 = 2;
    let is_dir = objtype == VDIR;
    let allocated = if is_dir {
        dir_alloc.or(file_alloc).unwrap_or(0)
    } else {
        file_alloc.or(dir_alloc).unwrap_or(0)
    };
    if name.is_empty() {
        return Err("getattrlistbulk: missing name".into());
    }
    let _ = end;
    Ok((
        DirEntryMeta {
            name,
            meta: EntryMeta {
                is_dir,
                dev,
                ino,
                allocated,
            },
        },
        start + length,
    ))
}

#[cfg(target_os = "macos")]
fn read_attrset(buf: &[u8], off: &mut usize) -> Result<libc::attribute_set_t, String> {
    Ok(libc::attribute_set_t {
        commonattr: read_u32_off(buf, off)?,
        volattr: read_u32_off(buf, off)?,
        dirattr: read_u32_off(buf, off)?,
        fileattr: read_u32_off(buf, off)?,
        forkattr: read_u32_off(buf, off)?,
    })
}

#[cfg(target_os = "macos")]
fn read_name(buf: &[u8], record_start: usize, off: &mut usize) -> Result<String, String> {
    let dataoffset = read_i32(buf, off)?;
    let length = read_u32_off(buf, off)? as usize;
    let name_at = (*off as i64 - 8 + dataoffset as i64) as usize;
    if length == 0 || name_at + length > buf.len() {
        return Err("getattrlistbulk: bad name reference".into());
    }
    let bytes = &buf[name_at..name_at + length];
    let bytes = bytes.split(|b| *b == 0).next().unwrap_or(bytes);
    let _ = record_start;
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

#[cfg(target_os = "macos")]
fn read_u32(buf: &[u8], off: usize) -> Result<u32, String> {
    let bytes = buf
        .get(off..off + 4)
        .ok_or_else(|| "getattrlistbulk: truncated u32".to_string())?;
    Ok(u32::from_le_bytes(bytes.try_into().unwrap()))
}

#[cfg(target_os = "macos")]
fn read_u32_off(buf: &[u8], off: &mut usize) -> Result<u32, String> {
    let v = read_u32(buf, *off)?;
    *off += 4;
    Ok(v)
}

#[cfg(target_os = "macos")]
fn read_i32(buf: &[u8], off: &mut usize) -> Result<i32, String> {
    let v = read_u32_off(buf, off)? as i32;
    Ok(v)
}

#[cfg(target_os = "macos")]
fn read_u64(buf: &[u8], off: &mut usize) -> Result<u64, String> {
    let bytes = buf
        .get(*off..*off + 8)
        .ok_or_else(|| "getattrlistbulk: truncated u64".to_string())?;
    *off += 8;
    Ok(u64::from_le_bytes(bytes.try_into().unwrap()))
}

#[cfg(target_os = "macos")]
fn read_i64(buf: &[u8], off: &mut usize) -> Result<i64, String> {
    Ok(read_u64(buf, off)? as i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    #[test]
    fn list_dir_matches_lstat_metadata() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join("sub")).unwrap();
        let mut f = fs::File::create(root.join("a.bin")).unwrap();
        f.write_all(&[7u8; 4096]).unwrap();
        fs::hard_link(root.join("a.bin"), root.join("b.bin")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("a.bin", root.join("link")).unwrap();

        let listed = list_dir(root).unwrap();
        let fallback = list_dir_lstat(root).unwrap();
        assert_eq!(listed.len(), fallback.len());
        for item in &listed {
            let other = fallback.iter().find(|e| e.name == item.name).unwrap();
            assert_eq!(item.meta.is_dir, other.meta.is_dir, "{}", item.name);
            assert_eq!(item.meta.ino, other.meta.ino, "{}", item.name);
            assert_eq!(item.meta.dev, other.meta.dev, "{}", item.name);
            assert_eq!(
                item.meta.allocated, other.meta.allocated,
                "{} allocated {} vs {}",
                item.name, item.meta.allocated, other.meta.allocated
            );
        }
    }
}
