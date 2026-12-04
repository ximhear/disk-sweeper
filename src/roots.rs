//! Top-level locations: the user's home folder plus every mounted drive/volume.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Root {
    pub label: String,
    pub path: PathBuf,
    /// Volume capacity and free space, when known.
    pub total: Option<u64>,
    pub available: Option<u64>,
}

impl Root {
    pub fn used(&self) -> Option<u64> {
        Some(self.total?.saturating_sub(self.available?))
    }
}

/// Lists the home folder first, then each mounted volume once.
pub fn list_roots() -> Vec<Root> {
    let mut roots = Vec::new();
    if let Some(home) = home_dir() {
        roots.push(Root {
            label: "~ (home)".into(),
            path: home,
            total: None,
            available: None,
        });
    }

    let mut seen = HashSet::new();
    let mut volumes: Vec<Root> = sysinfo::Disks::new_with_refreshed_list()
        .map(|disks| {
            disks
                .iter()
                .filter(|d| keep_mount(d.mount_point(), &d.file_system().to_string_lossy()))
                .filter(|d| seen.insert(d.mount_point().to_path_buf()))
                .map(|d| Root {
                    label: d.mount_point().display().to_string(),
                    path: d.mount_point().to_path_buf(),
                    total: Some(d.total_space()),
                    available: Some(d.available_space()),
                })
                .collect()
        })
        .unwrap_or_default();

    // sysinfo only enumerates local volumes on Windows, so mapped network
    // drives (and anything else with a drive letter) are added here.
    #[cfg(windows)]
    for root in windows_drives::list() {
        if seen.insert(root.path.clone()) {
            volumes.push(root);
        }
    }

    // The system root is always browsable, even if the disk query failed.
    let system_root = system_root();
    if !volumes.iter().any(|r| r.path == system_root) {
        volumes.push(Root {
            label: system_root.display().to_string(),
            path: system_root,
            total: None,
            available: None,
        });
    }
    volumes.sort_by(|a, b| a.path.cmp(&b.path));
    roots.extend(volumes);
    roots
}

/// Capacity and free space `(total, available)` of the volume holding `path`.
pub fn volume_space(path: &Path) -> Option<(u64, u64)> {
    #[cfg(windows)]
    {
        windows_drives::space_with_timeout(path)
    }
    #[cfg(not(windows))]
    {
        // The volume is the mount point that is the longest prefix of `path`.
        let disks = sysinfo::Disks::new_with_refreshed_list().ok()?;
        disks
            .iter()
            .filter(|d| path.starts_with(d.mount_point()))
            .max_by_key(|d| d.mount_point().as_os_str().len())
            .filter(|d| d.total_space() > 0)
            .map(|d| (d.total_space(), d.available_space()))
    }
}

fn keep_mount(mount: &Path, fs: &str) -> bool {
    let m = mount.to_string_lossy();
    if cfg!(target_os = "macos") {
        // APFS system/data/VM/preboot volumes are internals of "/".
        return !m.starts_with("/System/Volumes/") && !m.starts_with("/private/var/vm");
    }
    if cfg!(target_os = "linux") {
        const PSEUDO: &[&str] = &["squashfs", "overlay", "tmpfs", "devtmpfs", "proc", "sysfs"];
        return !PSEUDO.contains(&fs)
            && !m.starts_with("/snap/")
            && !m.starts_with("/proc")
            && !m.starts_with("/sys")
            && !m.starts_with("/run")
            && !m.starts_with("/dev")
            && !m.starts_with("/boot/efi");
    }
    true
}

#[cfg(windows)]
mod windows_drives {
    use super::Root;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::time::Duration;
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives,
    };

    // From WinBase.h (DRIVE_* return values of GetDriveTypeW).
    const DRIVE_UNKNOWN: u32 = 0;
    const DRIVE_NO_ROOT_DIR: u32 = 1;
    const DRIVE_REMOTE: u32 = 4;

    /// A disconnected network drive can block for a long time; don't let
    /// that freeze the location list.
    const REMOTE_TIMEOUT: Duration = Duration::from_millis(1500);

    pub fn list() -> Vec<Root> {
        let mask = unsafe { GetLogicalDrives() };
        (0..26u8)
            .filter(|i| mask & (1 << i) != 0)
            .filter_map(|i| {
                let path = PathBuf::from(format!("{}:\\", (b'A' + i) as char));
                let kind = unsafe { GetDriveTypeW(wide(&path).as_ptr()) };
                if kind == DRIVE_UNKNOWN || kind == DRIVE_NO_ROOT_DIR {
                    return None;
                }
                let remote = kind == DRIVE_REMOTE;
                let space = if remote {
                    space_with_timeout(&path)
                } else {
                    free_space(&path)
                };
                let mut label = path.display().to_string();
                if remote {
                    label.push_str(" (network)");
                }
                Some(Root {
                    label,
                    path,
                    total: space.map(|s| s.0),
                    available: space.map(|s| s.1),
                })
            })
            .collect()
    }

    /// Free space of any folder; gives up on a network drive that hangs.
    pub fn space_with_timeout(path: &std::path::Path) -> Option<(u64, u64)> {
        let (tx, rx) = mpsc::channel();
        let p = path.to_path_buf();
        std::thread::spawn(move || {
            let _ = tx.send(free_space(&p));
        });
        rx.recv_timeout(REMOTE_TIMEOUT).ok().flatten()
    }

    fn free_space(path: &std::path::Path) -> Option<(u64, u64)> {
        let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
        let ok = unsafe {
            GetDiskFreeSpaceExW(wide(path).as_ptr(), &mut avail, &mut total, &mut free)
        };
        (ok != 0).then_some((total, avail))
    }

    fn wide(path: &std::path::Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }
}

fn system_root() -> PathBuf {
    if cfg!(windows) {
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        PathBuf::from(format!("{drive}\\"))
    } else {
        PathBuf::from("/")
    }
}

pub fn home_dir() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Whether `path` is a top of the hierarchy, where "go up" leads back to the
/// root list.
pub fn is_top(path: &Path) -> bool {
    path.parent().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_system_root() {
        let roots = list_roots();
        assert!(roots.iter().any(|r| r.path == system_root()));
    }

    #[test]
    fn volume_of_home_has_space() {
        let home = home_dir().unwrap();
        let (total, free) = volume_space(&home).expect("volume space");
        assert!(total > 0 && free <= total);
    }

    #[test]
    fn top_detection() {
        assert!(is_top(&system_root()));
        assert!(!is_top(&system_root().join("x")));
    }
}
