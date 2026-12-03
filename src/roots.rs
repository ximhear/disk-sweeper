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
    fn top_detection() {
        assert!(is_top(&system_root()));
        assert!(!is_top(&system_root().join("x")));
    }
}
