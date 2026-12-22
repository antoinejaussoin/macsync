use std::ffi::CString;
use std::path::Path;

/// Free bytes available to non-root on the filesystem that holds `path`.
pub fn free_bytes(path: &Path) -> Option<u64> {
    let c = CString::new(path.to_str()?).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c.as_ptr(), &mut s) };
    if rc != 0 {
        return None;
    }
    let frsize = if s.f_frsize > 0 { s.f_frsize } else { s.f_bsize };
    Some((s.f_bavail as u64).saturating_mul(frsize as u64))
}

#[allow(dead_code)]
pub fn filesystem_name(path: &Path) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let c = CString::new(path.to_str()?).ok()?;
        let mut s: libc::statfs = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::statfs(c.as_ptr(), &mut s) };
        if rc != 0 {
            return None;
        }
        let bytes = unsafe { std::ffi::CStr::from_ptr(s.f_fstypename.as_ptr()) };
        Some(bytes.to_string_lossy().into_owned())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        None
    }
}
