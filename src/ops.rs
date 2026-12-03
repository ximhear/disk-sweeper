//! File operations that change the disk. Everything destructive lives here.
//!
//! Deletion either moves an item to the OS trash (default, recoverable) or
//! removes it permanently. Both work for files and whole folders. Protected
//! paths (volume roots, the home folder and its ancestors, OS system folders)
//! are refused before anything is touched, and every attempt is logged.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::roots;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeleteMode {
    /// Move to the OS trash / recycle bin.
    Trash,
    /// Remove from disk without going through the trash.
    Permanent,
}

impl DeleteMode {
    pub fn label(self) -> &'static str {
        match self {
            DeleteMode::Trash => "trash",
            DeleteMode::Permanent => "permanent",
        }
    }
}

/// System folders that must never be deleted, nor anything inside them.
fn system_dirs() -> Vec<PathBuf> {
    let list: &[&str] = if cfg!(target_os = "macos") {
        &[
            "/System",
            "/bin",
            "/sbin",
            "/usr/bin",
            "/usr/sbin",
            "/usr/lib",
            "/usr/libexec",
            "/usr/share",
            "/private/etc",
            "/private/var/db",
            "/dev",
            "/Library/Apple",
        ]
    } else if cfg!(target_os = "linux") {
        &[
            "/bin",
            "/sbin",
            "/boot",
            "/dev",
            "/etc",
            "/lib",
            "/lib32",
            "/lib64",
            "/proc",
            "/run",
            "/sys",
            "/usr/bin",
            "/usr/sbin",
            "/usr/lib",
            "/usr/lib64",
            "/usr/libexec",
            "/usr/share",
            "/usr/include",
        ]
    } else {
        &[]
    };
    let mut dirs: Vec<PathBuf> = list.iter().map(PathBuf::from).collect();
    if cfg!(windows) {
        let windir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        dirs.push(PathBuf::from(windir));
        for var in ["ProgramFiles", "ProgramFiles(x86)", "ProgramData"] {
            if let Ok(v) = std::env::var(var) {
                dirs.push(PathBuf::from(v));
            }
        }
    }
    dirs
}

/// Returns why `path` must not be deleted, or `None` if it may be.
pub fn protection_reason(
    path: &Path,
    home: Option<&Path>,
    volume_roots: &[PathBuf],
) -> Option<String> {
    if path.parent().is_none() {
        return Some("a drive root".into());
    }
    if volume_roots.iter().any(|r| r == path) {
        return Some("a volume mount point".into());
    }
    if let Some(home) = home
        && home.starts_with(path)
    {
        return Some("your home folder or one of its parents".into());
    }
    if let Some(sys) = system_dirs().iter().find(|s| path.starts_with(s)) {
        return Some(format!("inside the system folder {}", sys.display()));
    }
    None
}

/// Checks `path` against the protection rules for this machine.
pub fn check_deletable(path: &Path) -> Result<(), String> {
    let volume_roots: Vec<PathBuf> = roots::list_roots()
        .into_iter()
        .filter(|r| r.total.is_some())
        .map(|r| r.path)
        .collect();
    match protection_reason(path, roots::home_dir().as_deref(), &volume_roots) {
        Some(reason) => Err(format!("{} is protected: {reason}", path.display())),
        None => Ok(()),
    }
}

/// Deletes a file or a folder (with everything in it).
pub fn delete(path: &Path, mode: DeleteMode) -> Result<(), String> {
    check_deletable(path)?;
    let result = match mode {
        DeleteMode::Trash => trash::delete(path).map_err(|e| e.to_string()),
        DeleteMode::Permanent => remove_permanently(path).map_err(|e| e.to_string()),
    };
    log_delete(path, mode, &result);
    result
}

fn remove_permanently(path: &Path) -> std::io::Result<()> {
    // symlink_metadata: a link to a folder removes the link, never its target.
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// Where the delete log is kept.
pub fn log_path() -> Option<PathBuf> {
    let home = roots::home_dir()?;
    Some(if cfg!(target_os = "macos") {
        home.join("Library/Logs/disk-sweeper/delete.log")
    } else if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData/Local"))
            .join("disk-sweeper")
            .join("delete.log")
    } else {
        std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/state"))
            .join("disk-sweeper/delete.log")
    })
}

fn log_delete(path: &Path, mode: DeleteMode, result: &Result<(), String>) {
    let Some(log) = log_path() else { return };
    if let Some(dir) = log.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let status = match result {
        Ok(()) => "ok".to_string(),
        Err(e) => format!("error: {e}"),
    };
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&log) {
        let _ = writeln!(f, "{secs}\t{}\t{status}\t{}", mode.label(), path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protects_roots_home_and_system_dirs() {
        let home = PathBuf::from(if cfg!(windows) {
            r"C:\Users\me"
        } else {
            "/home/me"
        });
        let vols = vec![PathBuf::from(if cfg!(windows) {
            r"D:\"
        } else {
            "/mnt/data"
        })];
        let p = |s: &str| protection_reason(Path::new(s), Some(&home), &vols);

        if cfg!(windows) {
            assert!(p(r"C:\").is_some());
            assert!(p(r"C:\Users").is_some());
            assert!(p(r"C:\Users\me").is_some());
            assert!(p(r"D:\").is_some());
            assert!(p(r"C:\Users\me\Downloads").is_none());
        } else {
            assert!(p("/").is_some());
            assert!(p("/home").is_some());
            assert!(p("/home/me").is_some());
            assert!(p("/mnt/data").is_some());
            assert!(p("/home/me/Downloads").is_none());
            assert!(p("/mnt/data/old").is_none());
        }
        if cfg!(target_os = "linux") {
            assert!(p("/usr/lib/x86_64-linux-gnu").is_some());
            assert!(p("/etc").is_some());
            assert!(p("/usr/local/big").is_none());
        }
    }

    #[test]
    fn permanently_deletes_files_and_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("a.bin");
        fs::write(&file, b"hello").unwrap();
        let dir = tmp.path().join("folder");
        fs::create_dir_all(dir.join("nested/deeper")).unwrap();
        fs::write(dir.join("nested/deeper/x.bin"), b"x").unwrap();

        remove_permanently(&file).unwrap();
        remove_permanently(&dir).unwrap();
        assert!(!file.exists());
        assert!(!dir.exists());
    }

    #[cfg(unix)]
    #[test]
    fn deleting_a_symlink_keeps_its_target() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("keep.txt"), b"keep").unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        remove_permanently(&link).unwrap();
        assert!(!link.exists());
        assert!(target.join("keep.txt").exists());
    }
}
