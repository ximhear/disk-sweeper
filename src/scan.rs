//! Background directory scanning and the in-memory scan cache.
//!
//! A [`ScanJob`] scans one directory: it lists the direct children right away
//! and then computes each child folder's total allocated size in parallel on the
//! rayon pool. Sizes accumulate into atomics so the UI can show them growing
//! while the scan runs. Every directory finished along the way is stored in the
//! [`ScanCache`], so descending into a folder that was already covered by a
//! parent scan is instant.
//!
//! Nothing in this module depends on the UI, which keeps it unit-testable.

use std::collections::{HashMap, HashSet};
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rayon::prelude::*;

use crate::size::{self, FileId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    Symlink,
    Other,
    /// A directory we deliberately do not descend into during a parent scan
    /// (virtual filesystems, other volumes). It can still be opened directly.
    Skipped,
}

impl EntryKind {
    /// Whether the user can open this entry as a folder.
    pub fn is_container(self) -> bool {
        matches!(self, EntryKind::Dir | EntryKind::Skipped)
    }
}

/// One row of a directory listing.
#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub kind: EntryKind,
    /// Allocated bytes, including everything below a folder.
    pub size: u64,
    /// Number of entries below a folder (0 for files).
    pub items: u64,
    /// Entries below this one that could not be read.
    pub errors: u64,
    /// False while a folder's size is still being computed.
    pub complete: bool,
}

/// A fully scanned directory.
#[derive(Debug, Default)]
pub struct DirListing {
    pub entries: Vec<Entry>,
    /// Sum of the entries' sizes.
    pub size: u64,
    /// Number of entries below this directory, recursively.
    pub items: u64,
    pub errors: u64,
}

impl DirListing {
    fn from_entries(mut entries: Vec<Entry>) -> Self {
        entries.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
        let size = entries.iter().map(|e| e.size).sum();
        let items = entries.iter().map(|e| 1 + e.items).sum();
        let errors = entries.iter().map(|e| e.errors).sum();
        Self {
            entries,
            size,
            items,
            errors,
        }
    }
}

/// Completed directory listings keyed by path, shared between scans and the UI.
#[derive(Default)]
pub struct ScanCache {
    map: Mutex<HashMap<PathBuf, Arc<DirListing>>>,
}

impl ScanCache {
    pub fn get(&self, path: &Path) -> Option<Arc<DirListing>> {
        self.map.lock().unwrap().get(path).cloned()
    }

    fn insert(&self, path: PathBuf, listing: DirListing) {
        self.map.lock().unwrap().insert(path, Arc::new(listing));
    }

    /// Drops `path`, everything below it and every ancestor (whose totals
    /// include it), so the next visit rescans. Used by "rescan".
    pub fn invalidate(&self, path: &Path) {
        self.map
            .lock()
            .unwrap()
            .retain(|k, _| !k.starts_with(path) && !path.starts_with(k));
    }

    /// Removes one entry after it was deleted from disk and subtracts its size
    /// from every cached ancestor, so the UI updates without a rescan.
    /// Groundwork for the upcoming delete feature.
    #[allow(dead_code)]
    pub fn remove_entry(&self, path: &Path) {
        let mut map = self.map.lock().unwrap();
        map.retain(|k, _| !k.starts_with(path));
        let Some(parent) = path.parent() else { return };
        let Some(removed) = map
            .get(parent)
            .and_then(|l| l.entries.iter().find(|e| e.path == path).cloned())
        else {
            return;
        };
        let (size, items, errors) = (removed.size, removed.items + 1, removed.errors);

        // The parent loses the entry itself.
        if let Some(listing) = map.get(parent) {
            let entries = listing
                .entries
                .iter()
                .filter(|e| e.path != path)
                .cloned()
                .collect();
            map.insert(
                parent.to_path_buf(),
                Arc::new(DirListing::from_entries(entries)),
            );
        }
        // Each further ancestor shrinks the child entry that leads to `path`.
        let mut child = parent;
        while let Some(ancestor) = child.parent() {
            if let Some(listing) = map.get(ancestor) {
                let entries = listing
                    .entries
                    .iter()
                    .map(|e| {
                        let mut e = e.clone();
                        if e.path == child {
                            e.size = e.size.saturating_sub(size);
                            e.items = e.items.saturating_sub(items);
                            e.errors = e.errors.saturating_sub(errors);
                        }
                        e
                    })
                    .collect();
                map.insert(
                    ancestor.to_path_buf(),
                    Arc::new(DirListing::from_entries(entries)),
                );
            }
            child = ancestor;
        }
    }
}

/// Paths a scan of a parent folder does not descend into. They show up as
/// [`EntryKind::Skipped`] and are scanned only when opened directly.
pub fn default_skip_paths() -> Vec<PathBuf> {
    let paths: &[&str] = if cfg!(target_os = "linux") {
        &["/proc", "/sys", "/dev", "/run"]
    } else if cfg!(target_os = "macos") {
        // The Data volume is already reachable through firmlinks (/Users, ...),
        // and /Volumes holds other disks, which are listed as their own roots.
        &["/dev", "/System/Volumes/Data", "/Volumes"]
    } else {
        &[]
    };
    paths.iter().map(PathBuf::from).collect()
}

/// A child of the scanned folder whose size updates live.
struct LiveEntry {
    name: String,
    path: PathBuf,
    kind: EntryKind,
    size: AtomicU64,
    items: AtomicU64,
    errors: AtomicU64,
    done: AtomicBool,
}

/// A running (or finished) scan of one folder.
pub struct ScanJob {
    root: PathBuf,
    entries: OnceLock<Vec<LiveEntry>>,
    cancel: AtomicBool,
    finished: AtomicBool,
    scanned: AtomicU64,
    error: OnceLock<String>,
    started: Instant,
    finished_at: OnceLock<Duration>,
}

impl ScanJob {
    /// Starts scanning `root` on a background thread.
    pub fn start(root: PathBuf, cache: Arc<ScanCache>, skip: Arc<Vec<PathBuf>>) -> Arc<Self> {
        let job = Arc::new(Self {
            root,
            entries: OnceLock::new(),
            cancel: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            scanned: AtomicU64::new(0),
            error: OnceLock::new(),
            started: Instant::now(),
            finished_at: OnceLock::new(),
        });
        let worker = job.clone();
        std::thread::Builder::new()
            .name("disk-sweeper-scan".into())
            .spawn(move || {
                worker.run(&cache, &skip);
                let _ = worker.finished_at.set(worker.started.elapsed());
                worker.finished.store(true, Relaxed);
            })
            .expect("failed to spawn scan thread");
        job
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Relaxed)
    }

    pub fn is_finished(&self) -> bool {
        self.finished.load(Relaxed)
    }

    /// Entries examined so far, recursively.
    pub fn scanned(&self) -> u64 {
        self.scanned.load(Relaxed)
    }

    pub fn elapsed(&self) -> Duration {
        self.finished_at
            .get()
            .copied()
            .unwrap_or_else(|| self.started.elapsed())
    }

    /// Why the folder itself could not be read, if it could not.
    pub fn error(&self) -> Option<&str> {
        self.error.get().map(String::as_str)
    }

    /// The current state of the direct children, or `None` before the folder
    /// has been listed.
    pub fn snapshot(&self) -> Option<Vec<Entry>> {
        let entries = self.entries.get()?;
        Some(
            entries
                .iter()
                .map(|e| Entry {
                    name: e.name.clone(),
                    path: e.path.clone(),
                    kind: e.kind,
                    size: e.size.load(Relaxed),
                    items: e.items.load(Relaxed),
                    errors: e.errors.load(Relaxed),
                    complete: e.done.load(Relaxed),
                })
                .collect(),
        )
    }

    fn run(&self, cache: &ScanCache, skip: &[PathBuf]) {
        let walker = Walker {
            cache,
            skip,
            cancel: &self.cancel,
            scanned: &self.scanned,
            seen_files: Mutex::default(),
            seen_dirs: Mutex::default(),
        };
        if let Ok(meta) = fs::metadata(&self.root) {
            walker.first_visit_dir(&meta);
        }
        let read = match fs::read_dir(&self.root) {
            Ok(read) => read,
            Err(err) => {
                let _ = self.error.set(err.to_string());
                return;
            }
        };

        let mut live = Vec::new();
        let mut read_errors = 0;
        for dirent in read {
            let Ok(dirent) = dirent else {
                read_errors += 1;
                continue;
            };
            let path = dirent.path();
            let Ok(meta) = dirent.metadata() else {
                read_errors += 1;
                continue;
            };
            let (kind, own) = walker.classify(&path, &meta);
            self.scanned.fetch_add(1, Relaxed);
            live.push(LiveEntry {
                name: dirent.file_name().to_string_lossy().into_owned(),
                path,
                kind,
                size: AtomicU64::new(own),
                items: AtomicU64::new(0),
                errors: AtomicU64::new(0),
                done: AtomicBool::new(kind != EntryKind::Dir),
            });
        }
        let live = self.entries.get_or_init(|| live);

        live.par_iter()
            .filter(|e| e.kind == EntryKind::Dir)
            .for_each(|e| {
                let totals = walker.walk(&e.path, &e.size, &e.items);
                e.errors.store(totals.errors, Relaxed);
                e.done.store(true, Relaxed);
            });

        if self.is_cancelled() {
            return;
        }
        let mut listing = DirListing::from_entries(self.snapshot().unwrap_or_default());
        listing.errors += read_errors;
        cache.insert(self.root.clone(), listing);
    }
}

struct Walker<'a> {
    cache: &'a ScanCache,
    skip: &'a [PathBuf],
    cancel: &'a AtomicBool,
    scanned: &'a AtomicU64,
    /// Multi-linked files already counted (hard links).
    seen_files: Mutex<HashSet<FileId>>,
    /// Directories already counted (firmlinks, bind mounts).
    seen_dirs: Mutex<HashSet<FileId>>,
}

impl Walker<'_> {
    /// Returns false if this directory was already reached through another path.
    fn first_visit_dir(&self, meta: &Metadata) -> bool {
        match size::dir_id(meta) {
            Some(id) => self.seen_dirs.lock().unwrap().insert(id),
            None => true,
        }
    }

    /// Kind of an entry and the bytes it occupies by itself (a folder's own
    /// blocks, not its contents).
    fn classify(&self, path: &Path, meta: &Metadata) -> (EntryKind, u64) {
        let ft = meta.file_type();
        if ft.is_symlink() {
            (EntryKind::Symlink, size::file_size(path, meta).bytes)
        } else if ft.is_dir() {
            if self.skip.iter().any(|s| s == path) {
                (EntryKind::Skipped, 0)
            } else {
                (EntryKind::Dir, size::file_size(path, meta).bytes)
            }
        } else {
            let fs = size::file_size(path, meta);
            let counted = match (fs.multi_linked, fs.id) {
                (true, Some(id)) => self.seen_files.lock().unwrap().insert(id),
                _ => true,
            };
            let kind = if ft.is_file() {
                EntryKind::File
            } else {
                EntryKind::Other
            };
            (kind, if counted { fs.bytes } else { 0 })
        }
    }

    /// Scans the contents of `dir`. Bytes and entry counts are added to the
    /// `live_*` counters as they are found, so the UI sees progress, and the
    /// totals for `dir` itself are returned. Every directory completed along the
    /// way is cached.
    fn walk(&self, dir: &Path, live_size: &AtomicU64, live_items: &AtomicU64) -> Totals {
        if self.cancel.load(Relaxed) {
            return Totals::default();
        }
        if let Some(listing) = self.cache.get(dir) {
            live_size.fetch_add(listing.size, Relaxed);
            live_items.fetch_add(listing.items, Relaxed);
            self.scanned.fetch_add(listing.items, Relaxed);
            return Totals {
                size: listing.size,
                items: listing.items,
                errors: listing.errors,
            };
        }
        let Ok(read) = fs::read_dir(dir) else {
            return Totals {
                errors: 1,
                ..Totals::default()
            };
        };

        let mut entries = Vec::new();
        let mut subdirs = Vec::new();
        let mut read_errors = 0;
        for dirent in read {
            if self.cancel.load(Relaxed) {
                return Totals::default();
            }
            let Ok(dirent) = dirent else {
                read_errors += 1;
                continue;
            };
            let path = dirent.path();
            let Ok(meta) = dirent.metadata() else {
                read_errors += 1;
                continue;
            };
            let (mut kind, own) = self.classify(&path, &meta);
            if kind == EntryKind::Dir && !self.first_visit_dir(&meta) {
                // Same directory reached twice (firmlink, bind mount): count once.
                kind = EntryKind::Skipped;
            }
            live_size.fetch_add(own, Relaxed);
            live_items.fetch_add(1, Relaxed);
            self.scanned.fetch_add(1, Relaxed);
            let entry = Entry {
                name: dirent.file_name().to_string_lossy().into_owned(),
                path,
                kind,
                size: own,
                items: 0,
                errors: 0,
                complete: true,
            };
            if kind == EntryKind::Dir {
                subdirs.push(entry);
            } else {
                entries.push(entry);
            }
        }

        let finished: Vec<Entry> = subdirs
            .into_par_iter()
            .map(|mut entry| {
                let t = self.walk(&entry.path, live_size, live_items);
                entry.size += t.size;
                entry.items = t.items;
                entry.errors = t.errors;
                entry
            })
            .collect();
        entries.extend(finished);

        if self.cancel.load(Relaxed) {
            return Totals::default();
        }
        let mut listing = DirListing::from_entries(entries);
        listing.errors += read_errors;
        let totals = Totals {
            size: listing.size,
            items: listing.items,
            errors: listing.errors,
        };
        self.cache.insert(dir.to_path_buf(), listing);
        totals
    }
}

#[derive(Default)]
struct Totals {
    size: u64,
    items: u64,
    errors: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write(path: &Path, bytes: usize) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut f = fs::File::create(path).unwrap();
        f.write_all(&vec![7u8; bytes]).unwrap();
        f.sync_all().unwrap();
    }

    fn scan(root: &Path, cache: &Arc<ScanCache>, skip: Vec<PathBuf>) -> Arc<ScanJob> {
        let job = ScanJob::start(root.to_path_buf(), cache.clone(), Arc::new(skip));
        let deadline = Instant::now() + Duration::from_secs(20);
        while !job.is_finished() {
            assert!(Instant::now() < deadline, "scan timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
        job
    }

    fn entry<'a>(listing: &'a DirListing, name: &str) -> &'a Entry {
        listing.entries.iter().find(|e| e.name == name).unwrap()
    }

    #[test]
    fn sizes_add_up_and_are_sorted() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("big/a.bin"), 300_000);
        write(&root.join("big/deep/b.bin"), 200_000);
        write(&root.join("small/c.bin"), 10_000);
        write(&root.join("top.bin"), 50_000);

        let cache = Arc::new(ScanCache::default());
        let job = scan(root, &cache, vec![]);
        assert!(job.error().is_none());

        let listing = cache.get(root).expect("root cached");
        let names: Vec<_> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["big", "top.bin", "small"]);

        let big = entry(&listing, "big");
        assert_eq!(big.kind, EntryKind::Dir);
        assert!(big.size >= 500_000, "big = {}", big.size);
        assert_eq!(big.items, 3); // a.bin, deep, deep/b.bin
        assert_eq!(
            listing.size,
            listing.entries.iter().map(|e| e.size).sum::<u64>()
        );

        // Sub-folders were cached by the parent scan, with consistent totals.
        let big_listing = cache.get(&root.join("big")).expect("subdir cached");
        assert!(cache.get(&root.join("big/deep")).is_some());
        // The folder entry = its contents plus the folder's own blocks.
        assert!(big.size >= big_listing.size);
        assert!(big.size - big_listing.size < 64 * 1024);

        // Live snapshot agrees with the cache once finished.
        let snap = job.snapshot().unwrap();
        let snap_big = snap.iter().find(|e| e.name == "big").unwrap();
        assert!(snap_big.complete);
        assert_eq!(snap_big.size, big.size);
    }

    #[test]
    fn skipped_paths_are_listed_but_not_descended() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("virtual/huge.bin"), 100_000);
        let cache = Arc::new(ScanCache::default());
        scan(root, &cache, vec![root.join("virtual")]);
        let listing = cache.get(root).unwrap();
        let v = entry(&listing, "virtual");
        assert_eq!(v.kind, EntryKind::Skipped);
        assert_eq!(v.size, 0);
        assert!(cache.get(&root.join("virtual")).is_none());
    }

    #[test]
    fn missing_folder_reports_error() {
        let cache = Arc::new(ScanCache::default());
        let job = scan(Path::new("/definitely/not/here"), &cache, vec![]);
        assert!(job.error().is_some());
        assert!(job.snapshot().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn hard_links_count_once_and_symlinks_are_not_followed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("a/data.bin"), 400_000);
        fs::create_dir_all(root.join("b")).unwrap();
        fs::hard_link(root.join("a/data.bin"), root.join("b/data.bin")).unwrap();
        std::os::unix::fs::symlink(root.join("a"), root.join("link")).unwrap();

        let cache = Arc::new(ScanCache::default());
        scan(root, &cache, vec![]);
        let listing = cache.get(root).unwrap();
        let a = entry(&listing, "a").size;
        let b = entry(&listing, "b").size;
        // One of the two folders gets the bytes, the other only its own blocks.
        assert!(a.max(b) >= 400_000);
        assert!(a.min(b) < 100_000, "a={a} b={b}");
        let link = entry(&listing, "link");
        assert_eq!(link.kind, EntryKind::Symlink);
        assert!(link.size < 100_000);
    }

    #[test]
    fn rescan_reuses_cache_and_invalidate_clears_ancestors() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("x/y/z.bin"), 20_000);
        let cache = Arc::new(ScanCache::default());
        scan(&root.join("x/y"), &cache, vec![]);
        assert!(cache.get(&root.join("x/y")).is_some());
        scan(root, &cache, vec![]);
        assert!(cache.get(root).is_some());

        cache.invalidate(&root.join("x"));
        assert!(cache.get(root).is_none(), "ancestor dropped");
        assert!(cache.get(&root.join("x")).is_none());
        assert!(cache.get(&root.join("x/y")).is_none(), "descendant dropped");
    }

    #[test]
    fn remove_entry_updates_all_ancestors() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("p/q/victim.bin"), 300_000);
        write(&root.join("p/q/keep.bin"), 10_000);
        let cache = Arc::new(ScanCache::default());
        scan(root, &cache, vec![]);

        let before_root = cache.get(root).unwrap().size;
        let before_p = entry(&cache.get(root).unwrap(), "p").size;
        let victim = entry(&cache.get(&root.join("p/q")).unwrap(), "victim.bin").clone();

        cache.remove_entry(&victim.path);

        let q = cache.get(&root.join("p/q")).unwrap();
        assert!(q.entries.iter().all(|e| e.name != "victim.bin"));
        assert_eq!(q.items, 1);
        assert_eq!(cache.get(root).unwrap().size, before_root - victim.size);
        assert_eq!(
            entry(&cache.get(root).unwrap(), "p").size,
            before_p - victim.size
        );
        assert_eq!(entry(&cache.get(&root.join("p")).unwrap(), "q").items, 1);
    }
}
