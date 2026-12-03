//! Allocated (on-disk) size of a single file, per platform, and size formatting.
//!
//! We report how much space a file actually occupies on disk rather than its
//! logical length, so sparse files, compressed files and cloud placeholders are
//! not overstated.

use std::fs::Metadata;
use std::path::Path;

/// Identity of a file for hard-link / firmlink de-duplication: (device, inode).
pub type FileId = (u64, u64);

/// Allocated size in bytes plus, where the platform exposes it, a stable file id
/// and whether the file may be reachable through more than one path.
pub struct FileSize {
    pub bytes: u64,
    pub id: Option<FileId>,
    pub multi_linked: bool,
}

#[cfg(unix)]
pub fn file_size(_path: &Path, meta: &Metadata) -> FileSize {
    use std::os::unix::fs::MetadataExt;
    FileSize {
        // st_blocks is always in 512-byte units, regardless of the fs block size.
        bytes: meta.blocks().saturating_mul(512),
        id: Some((meta.dev(), meta.ino())),
        multi_linked: meta.nlink() > 1,
    }
}

#[cfg(unix)]
pub fn dir_id(meta: &Metadata) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.dev(), meta.ino()))
}

#[cfg(windows)]
pub fn file_size(path: &Path, meta: &Metadata) -> FileSize {
    FileSize {
        bytes: windows::allocated_size(path).unwrap_or(meta.len()),
        id: None,
        multi_linked: false,
    }
}

#[cfg(windows)]
pub fn dir_id(_meta: &Metadata) -> Option<FileId> {
    None
}

#[cfg(not(any(unix, windows)))]
pub fn file_size(_path: &Path, meta: &Metadata) -> FileSize {
    FileSize {
        bytes: meta.len(),
        id: None,
        multi_linked: false,
    }
}

#[cfg(not(any(unix, windows)))]
pub fn dir_id(_meta: &Metadata) -> Option<FileId> {
    None
}

#[cfg(windows)]
mod windows {
    use std::collections::HashMap;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, Path, PathBuf};
    use std::sync::{Mutex, OnceLock};
    use windows_sys::Win32::Foundation::{GetLastError, NO_ERROR};
    use windows_sys::Win32::Storage::FileSystem::{
        GetCompressedFileSizeW, GetDiskFreeSpaceW, INVALID_FILE_SIZE,
    };

    fn wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    /// Cluster size of the volume that holds `path`, cached per drive prefix.
    fn cluster_size(path: &Path) -> u64 {
        static CACHE: OnceLock<Mutex<HashMap<PathBuf, u64>>> = OnceLock::new();
        let root: PathBuf = path
            .components()
            .take_while(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
            .collect();
        let cache = CACHE.get_or_init(Default::default);
        if let Some(&size) = cache.lock().unwrap().get(&root) {
            return size;
        }
        let mut sectors = 0u32;
        let mut bytes = 0u32;
        let mut free = 0u32;
        let mut total = 0u32;
        let w = wide(root.as_os_str());
        let ok = unsafe {
            GetDiskFreeSpaceW(w.as_ptr(), &mut sectors, &mut bytes, &mut free, &mut total)
        };
        let size = if ok != 0 {
            (sectors as u64 * bytes as u64).max(1)
        } else {
            1
        };
        cache.lock().unwrap().insert(root, size);
        size
    }

    /// Compressed/sparse-aware size rounded up to whole clusters.
    pub fn allocated_size(path: &Path) -> Option<u64> {
        let w = wide(path.as_os_str());
        let mut high = 0u32;
        let low = unsafe { GetCompressedFileSizeW(w.as_ptr(), &mut high) };
        if low == INVALID_FILE_SIZE && unsafe { GetLastError() } != NO_ERROR {
            return None;
        }
        let size = ((high as u64) << 32) | low as u64;
        let cluster = cluster_size(path);
        Some(size.div_ceil(cluster) * cluster)
    }
}

/// Formats a byte count with binary units (KiB, MiB, ...), like `du -h`.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Formats a count with thousands separators: 1234567 -> "1,234,567".
pub fn format_count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_bytes() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1024), "1.0 KiB");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(format_bytes(200 * 1024 * 1024), "200 MiB");
        assert_eq!(format_bytes(5 * 1024 * 1024 * 1024), "5.0 GiB");
    }

    #[test]
    fn formats_counts() {
        assert_eq!(format_count(0), "0");
        assert_eq!(format_count(999), "999");
        assert_eq!(format_count(1000), "1,000");
        assert_eq!(format_count(1234567), "1,234,567");
    }

    #[cfg(unix)]
    #[test]
    fn sparse_file_reports_allocated_not_logical_size() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sparse");
        let f = std::fs::File::create(&path).unwrap();
        f.set_len(1 << 30).unwrap(); // 1 GiB logical, nothing written
        let meta = std::fs::symlink_metadata(&path).unwrap();
        let size = file_size(&path, &meta);
        assert!(
            size.bytes < 1 << 20,
            "allocated {} should be far below 1 GiB",
            size.bytes
        );
    }
}
