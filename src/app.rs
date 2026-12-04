//! The GPUI view: location list, folder list, status bar and vim-style keys.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    App, ClickEvent, Context, FocusHandle, FontWeight, KeyBinding, KeyDownEvent, Rgba,
    ScrollStrategy, SharedString, Task, UniformListScrollHandle, Window, actions, colors::Colors,
    div, prelude::*, px, relative, rgb, uniform_list,
};

use crate::ops::{self, DeleteMode};
use crate::roots::{self, Root};
use crate::scan::{Entry, EntryKind, ScanCache, ScanJob, default_skip_paths};
use crate::size::{format_bytes, format_count};

const CONTEXT: &str = "DiskSweeper";
const ROW_HEIGHT: f32 = 26.;
const TICK: Duration = Duration::from_millis(150);
const MONO: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else if cfg!(windows) {
    "Consolas"
} else {
    "DejaVu Sans Mono"
};

actions!(
    disk_sweeper,
    [
        /// j / down
        SelectNext,
        /// k / up
        SelectPrev,
        /// l / enter / right
        Open,
        /// h / backspace / left
        Back,
        /// gg
        SelectFirst,
        /// G
        SelectLast,
        /// ctrl-d
        HalfPageDown,
        /// ctrl-u
        HalfPageUp,
        /// ctrl-f / pagedown
        PageDown,
        /// ctrl-b / pageup
        PageUp,
        /// H
        ScreenTop,
        /// M
        ScreenMiddle,
        /// L
        ScreenBottom,
        /// r
        Rescan,
        /// s
        ToggleSort,
        /// ~
        GoHome,
        /// ?
        ToggleHelp,
        /// esc
        Cancel,
        /// q
        Quit,
        /// space / v
        ToggleMark,
        /// dd
        DeleteToTrash,
        /// D
        DeletePermanently,
        /// y / enter in the confirm dialog
        ConfirmYes,
        /// n / esc in the confirm dialog
        ConfirmNo,
    ]
);

const CONFIRM_CONTEXT: &str = "DiskSweeperConfirm";

pub fn bind_keys(cx: &mut App) {
    let c = Some(CONTEXT);
    cx.bind_keys([
        KeyBinding::new("j", SelectNext, c),
        KeyBinding::new("down", SelectNext, c),
        KeyBinding::new("k", SelectPrev, c),
        KeyBinding::new("up", SelectPrev, c),
        KeyBinding::new("l", Open, c),
        KeyBinding::new("enter", Open, c),
        KeyBinding::new("right", Open, c),
        KeyBinding::new("h", Back, c),
        KeyBinding::new("backspace", Back, c),
        KeyBinding::new("left", Back, c),
        KeyBinding::new("g g", SelectFirst, c),
        KeyBinding::new("home", SelectFirst, c),
        KeyBinding::new("shift-g", SelectLast, c),
        KeyBinding::new("end", SelectLast, c),
        KeyBinding::new("ctrl-d", HalfPageDown, c),
        KeyBinding::new("ctrl-u", HalfPageUp, c),
        KeyBinding::new("ctrl-f", PageDown, c),
        KeyBinding::new("pagedown", PageDown, c),
        KeyBinding::new("ctrl-b", PageUp, c),
        KeyBinding::new("pageup", PageUp, c),
        KeyBinding::new("shift-h", ScreenTop, c),
        KeyBinding::new("shift-m", ScreenMiddle, c),
        KeyBinding::new("shift-l", ScreenBottom, c),
        KeyBinding::new("r", Rescan, c),
        KeyBinding::new("s", ToggleSort, c),
        KeyBinding::new("~", GoHome, c),
        KeyBinding::new("shift-`", GoHome, c),
        KeyBinding::new("?", ToggleHelp, c),
        KeyBinding::new("shift-/", ToggleHelp, c),
        KeyBinding::new("escape", Cancel, c),
        KeyBinding::new("q", Quit, c),
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("space", ToggleMark, c),
        KeyBinding::new("v", ToggleMark, c),
        KeyBinding::new("d d", DeleteToTrash, c),
        KeyBinding::new("shift-d", DeletePermanently, c),
        KeyBinding::new("y", ConfirmYes, Some(CONFIRM_CONTEXT)),
        KeyBinding::new("enter", ConfirmYes, Some(CONFIRM_CONTEXT)),
        KeyBinding::new("n", ConfirmNo, Some(CONFIRM_CONTEXT)),
        KeyBinding::new("escape", ConfirmNo, Some(CONFIRM_CONTEXT)),
        KeyBinding::new("q", ConfirmNo, Some(CONFIRM_CONTEXT)),
    ]);
}

const HELP: &[(&str, &str)] = &[
    ("j / k", "move down / up (count: 5j)"),
    ("l / Enter", "open folder"),
    ("h / Backspace", "go to parent (top: location list)"),
    ("gg / G", "first / last item (5G: item 5)"),
    ("Ctrl-d / Ctrl-u", "half page down / up"),
    ("Ctrl-f / Ctrl-b", "page down / up"),
    ("H / M / L", "top / middle / bottom of screen"),
    ("r", "rescan this folder"),
    ("s", "sort by size / name"),
    ("~", "home folder"),
    ("?", "toggle this help"),
    ("Space / v", "mark / unmark item"),
    ("dd", "move selected or marked items to Trash"),
    ("D", "delete permanently (asks twice)"),
    ("Esc", "clear marks / close help"),
    ("q", "quit"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
enum Location {
    Roots,
    Dir(PathBuf),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortBy {
    Size,
    Name,
}

#[derive(Clone)]
struct Row {
    name: SharedString,
    path: PathBuf,
    /// `None` for a location in the root list.
    kind: Option<EntryKind>,
    size: Option<u64>,
    items: u64,
    errors: u64,
    complete: bool,
    /// Extra text for root rows: "123 GiB free of 500 GiB".
    detail: Option<SharedString>,
    /// Bar fill for root rows (used / total).
    fill: Option<f32>,
}

impl Row {
    fn from_entry(e: &Entry) -> Self {
        Self {
            name: e.name.clone().into(),
            path: e.path.clone(),
            kind: Some(e.kind),
            size: (e.kind != EntryKind::Skipped).then_some(e.size),
            items: e.items,
            errors: e.errors,
            complete: e.complete,
            detail: None,
            fill: None,
        }
    }

    fn from_root(r: &Root) -> Self {
        let detail = match (r.total, r.available) {
            (Some(total), Some(free)) => {
                Some(format!("{} free of {}", format_bytes(free), format_bytes(total)).into())
            }
            _ => None,
        };
        let fill = match (r.used(), r.total) {
            (Some(used), Some(total)) if total > 0 => Some(used as f32 / total as f32),
            _ => None,
        };
        Self {
            name: r.label.clone().into(),
            path: r.path.clone(),
            kind: None,
            size: r.used(),
            items: 0,
            errors: 0,
            complete: true,
            detail,
            fill,
        }
    }

    fn can_open(&self) -> bool {
        self.kind.is_none_or(EntryKind::is_container)
    }
}

struct PendingDelete {
    targets: Vec<Row>,
    mode: DeleteMode,
    /// Permanent delete asks twice; true after the first "y".
    confirmed_once: bool,
}

pub struct DiskSweeper {
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    location: Location,
    rows: Vec<Row>,
    selected: usize,
    cache: Arc<ScanCache>,
    skip: Arc<Vec<PathBuf>>,
    /// Scan of the folder on screen, while it runs.
    job: Option<Arc<ScanJob>>,
    /// Scans of ancestor folders, kept running to fill the cache.
    background: Vec<Arc<ScanJob>>,
    sort: SortBy,
    count: Option<usize>,
    /// Whether the cursor should stay on the same item when rows re-sort
    /// during a scan. False until the user moves, so the cursor stays on top.
    follow: bool,
    show_help: bool,
    message: Option<SharedString>,
    /// `(total, available)` of the volume holding the folder on screen.
    volume: Option<(u64, u64)>,
    /// Items marked with Space/v in the current folder.
    marked: HashSet<PathBuf>,
    /// Delete waiting for confirmation.
    confirm: Option<PendingDelete>,
    /// Delete running in the background.
    deleting: Option<Task<()>>,
    _ticker: Task<()>,
}

impl DiskSweeper {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let ticker = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let alive = this.update(cx, |this, cx| {
                    if this.job.is_some() {
                        this.refresh();
                        cx.notify();
                    }
                    this.background
                        .retain(|j| !j.is_finished() && !j.is_cancelled());
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        let mut this = Self {
            focus,
            scroll: UniformListScrollHandle::new(),
            location: Location::Roots,
            rows: Vec::new(),
            selected: 0,
            cache: Arc::new(ScanCache::default()),
            skip: Arc::new(default_skip_paths()),
            job: None,
            background: Vec::new(),
            sort: SortBy::Size,
            count: None,
            follow: false,
            show_help: false,
            message: None,
            volume: None,
            marked: HashSet::new(),
            confirm: None,
            deleting: None,
            _ticker: ticker,
        };
        this.navigate(Location::Roots, None);
        this
    }

    // ---- navigation -------------------------------------------------------

    fn navigate(&mut self, location: Location, select: Option<PathBuf>) {
        // Keep scans of folders that contain the new location (they fill the
        // cache for it); cancel the rest.
        let target = match &location {
            Location::Dir(p) => Some(p.clone()),
            Location::Roots => None,
        };
        let keep = |job: &ScanJob| target.as_ref().is_some_and(|t| t.starts_with(job.root()));
        if let Some(job) = self.job.take() {
            if keep(&job) && target.as_deref() != Some(job.root()) {
                self.background.push(job);
            } else if target.as_deref() == Some(job.root()) {
                self.job = Some(job);
            } else {
                job.cancel();
            }
        }
        self.background.retain(|job| {
            let k = keep(job);
            if !k {
                job.cancel();
            }
            k
        });

        self.location = location;
        self.update_volume();
        self.message = None;
        self.marked.clear();
        self.confirm = None;
        if let Location::Dir(path) = &self.location
            && self.cache.get(path).is_none()
            && self.job.is_none()
        {
            self.job = Some(ScanJob::start(
                path.clone(),
                self.cache.clone(),
                self.skip.clone(),
            ));
        }
        self.rows.clear();
        self.follow = select.is_some();
        self.refresh();
        self.selected = select
            .and_then(|p| self.rows.iter().position(|r| r.path == p))
            .unwrap_or(0);
        self.scroll
            .scroll_to_item_strict(self.selected, ScrollStrategy::Center);
    }

    fn update_volume(&mut self) {
        self.volume = match &self.location {
            Location::Dir(path) => roots::volume_space(path),
            Location::Roots => None,
        };
    }

    /// Rebuilds the rows from the cache or the running scan, keeping the
    /// selection on the same item.
    fn refresh(&mut self) {
        let selected_path = self.rows.get(self.selected).map(|r| r.path.clone());
        self.rows = match &self.location {
            Location::Roots => roots::list_roots().iter().map(Row::from_root).collect(),
            Location::Dir(path) => {
                if let Some(listing) = self.cache.get(path) {
                    self.job = None;
                    listing.entries.iter().map(Row::from_entry).collect()
                } else if let Some(job) = &self.job {
                    if let Some(err) = job.error() {
                        self.message = Some(format!("Cannot read folder: {err}").into());
                    }
                    if job.is_finished() && !job.is_cancelled() {
                        let rows = job.snapshot().unwrap_or_default();
                        self.job = None;
                        rows.iter().map(Row::from_entry).collect()
                    } else {
                        job.snapshot()
                            .unwrap_or_default()
                            .iter()
                            .map(Row::from_entry)
                            .collect()
                    }
                } else {
                    Vec::new()
                }
            }
        };
        if self.location != Location::Roots {
            self.sort_rows();
        }
        if let Some(path) = selected_path.filter(|_| self.follow)
            && let Some(ix) = self.rows.iter().position(|r| r.path == path)
        {
            self.selected = ix;
        }
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
    }

    fn sort_rows(&mut self) {
        match self.sort {
            SortBy::Size => self.rows.sort_by(|a, b| {
                b.size
                    .unwrap_or(0)
                    .cmp(&a.size.unwrap_or(0))
                    .then_with(|| a.name.cmp(&b.name))
            }),
            SortBy::Name => self
                .rows
                .sort_by_key(|r| (!r.can_open(), r.name.to_lowercase())),
        }
    }

    fn current_dir(&self) -> Option<&Path> {
        match &self.location {
            Location::Dir(p) => Some(p),
            Location::Roots => None,
        }
    }

    // ---- selection helpers -------------------------------------------------

    fn take_count(&mut self) -> Option<usize> {
        self.count.take()
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        if self.deleting.is_none() {
            self.message = None;
        }
        let old = self.selected;
        self.selected = ix.min(self.rows.len() - 1);
        self.follow = true;
        let strategy = if self.selected > old {
            ScrollStrategy::Bottom
        } else {
            ScrollStrategy::Top
        };
        self.scroll.scroll_to_item(self.selected, strategy);
        cx.notify();
    }

    fn visible_rows(&self) -> usize {
        let state = self.scroll.0.borrow();
        state
            .last_item_size
            .map(|s| (f32::from(s.item.height) / ROW_HEIGHT).floor() as usize)
            .unwrap_or(20)
            .max(1)
    }

    /// Index of the first row on screen.
    fn top_index(&self) -> usize {
        let offset = -f32::from(self.scroll.0.borrow().base_handle.offset().y);
        (offset / ROW_HEIGHT).round().max(0.) as usize
    }

    fn move_by(&mut self, delta: isize, cx: &mut Context<Self>) {
        let ix = (self.selected as isize + delta).max(0) as usize;
        self.select(ix, cx);
    }

    // ---- actions -----------------------------------------------------------

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        let n = self.take_count().unwrap_or(1) as isize;
        self.move_by(n, cx);
    }

    fn select_prev(&mut self, _: &SelectPrev, _: &mut Window, cx: &mut Context<Self>) {
        let n = self.take_count().unwrap_or(1) as isize;
        self.move_by(-n, cx);
    }

    fn select_first(&mut self, _: &SelectFirst, _: &mut Window, cx: &mut Context<Self>) {
        let ix = self.take_count().map_or(0, |n| n.saturating_sub(1));
        self.select(ix, cx);
    }

    fn select_last(&mut self, _: &SelectLast, _: &mut Window, cx: &mut Context<Self>) {
        let ix = match self.take_count() {
            Some(n) => n.saturating_sub(1),
            None => self.rows.len().saturating_sub(1),
        };
        self.select(ix, cx);
    }

    fn half_page_down(&mut self, _: &HalfPageDown, _: &mut Window, cx: &mut Context<Self>) {
        self.count = None;
        self.move_by((self.visible_rows() / 2).max(1) as isize, cx);
    }

    fn half_page_up(&mut self, _: &HalfPageUp, _: &mut Window, cx: &mut Context<Self>) {
        self.count = None;
        self.move_by(-((self.visible_rows() / 2).max(1) as isize), cx);
    }

    fn page_down(&mut self, _: &PageDown, _: &mut Window, cx: &mut Context<Self>) {
        self.count = None;
        self.move_by(self.visible_rows() as isize, cx);
    }

    fn page_up(&mut self, _: &PageUp, _: &mut Window, cx: &mut Context<Self>) {
        self.count = None;
        self.move_by(-(self.visible_rows() as isize), cx);
    }

    fn screen_top(&mut self, _: &ScreenTop, _: &mut Window, cx: &mut Context<Self>) {
        self.count = None;
        let top = self.top_index();
        self.select(top, cx);
    }

    fn screen_middle(&mut self, _: &ScreenMiddle, _: &mut Window, cx: &mut Context<Self>) {
        self.count = None;
        let top = self.top_index();
        let last = (top + self.visible_rows())
            .min(self.rows.len())
            .saturating_sub(1);
        self.select((top + last) / 2, cx);
    }

    fn screen_bottom(&mut self, _: &ScreenBottom, _: &mut Window, cx: &mut Context<Self>) {
        self.count = None;
        let top = self.top_index();
        self.select(top + self.visible_rows().saturating_sub(1), cx);
    }

    fn open(&mut self, _: &Open, _: &mut Window, cx: &mut Context<Self>) {
        self.count = None;
        self.open_selected(cx);
    }

    fn open_selected(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(self.selected) else {
            return;
        };
        if row.can_open() {
            self.navigate(Location::Dir(row.path.clone()), None);
            cx.notify();
        }
    }

    fn back(&mut self, _: &Back, _: &mut Window, cx: &mut Context<Self>) {
        self.count = None;
        let Some(dir) = self.current_dir().map(Path::to_path_buf) else {
            return;
        };
        match dir.parent() {
            Some(parent) if !roots::is_top(&dir) => {
                self.navigate(Location::Dir(parent.to_path_buf()), Some(dir));
            }
            _ => self.navigate(Location::Roots, Some(dir)),
        }
        cx.notify();
    }

    fn rescan(&mut self, _: &Rescan, _: &mut Window, cx: &mut Context<Self>) {
        self.count = None;
        let selected = self.rows.get(self.selected).map(|r| r.path.clone());
        if let Some(dir) = self.current_dir().map(Path::to_path_buf) {
            if let Some(job) = self.job.take() {
                job.cancel();
            }
            self.cache.invalidate(&dir);
            self.navigate(Location::Dir(dir), selected);
        } else {
            self.navigate(Location::Roots, selected);
        }
        cx.notify();
    }

    fn toggle_sort(&mut self, _: &ToggleSort, _: &mut Window, cx: &mut Context<Self>) {
        self.count = None;
        self.sort = match self.sort {
            SortBy::Size => SortBy::Name,
            SortBy::Name => SortBy::Size,
        };
        self.refresh();
        self.scroll
            .scroll_to_item(self.selected, ScrollStrategy::Center);
        cx.notify();
    }

    fn go_home(&mut self, _: &GoHome, _: &mut Window, cx: &mut Context<Self>) {
        self.count = None;
        if let Some(home) = roots::home_dir() {
            self.navigate(Location::Dir(home), None);
            cx.notify();
        }
    }

    fn toggle_help(&mut self, _: &ToggleHelp, _: &mut Window, cx: &mut Context<Self>) {
        self.show_help = !self.show_help;
        cx.notify();
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        self.count = None;
        if self.show_help {
            self.show_help = false;
        } else {
            self.marked.clear();
        }
        cx.notify();
    }

    fn quit(&mut self, _: &Quit, _: &mut Window, cx: &mut Context<Self>) {
        cx.quit();
    }

    // ---- delete ------------------------------------------------------------

    fn toggle_mark(&mut self, _: &ToggleMark, _: &mut Window, cx: &mut Context<Self>) {
        self.count = None;
        if self.location == Location::Roots {
            return;
        }
        let Some(row) = self.rows.get(self.selected) else {
            return;
        };
        if !self.marked.remove(&row.path) {
            self.marked.insert(row.path.clone());
        }
        self.move_by(1, cx);
        cx.notify();
    }

    fn delete_to_trash(&mut self, _: &DeleteToTrash, _: &mut Window, cx: &mut Context<Self>) {
        self.request_delete(DeleteMode::Trash, cx);
    }

    fn delete_permanently(
        &mut self,
        _: &DeletePermanently,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.request_delete(DeleteMode::Permanent, cx);
    }

    /// Collects the targets (marked items, else the selected one), checks
    /// them and opens the confirm dialog.
    fn request_delete(&mut self, mode: DeleteMode, cx: &mut Context<Self>) {
        self.count = None;
        if self.location == Location::Roots || self.deleting.is_some() {
            return;
        }
        if self.job.is_some() {
            self.message = Some("Wait for the scan to finish before deleting".into());
            cx.notify();
            return;
        }
        let targets: Vec<Row> = if self.marked.is_empty() {
            self.rows.get(self.selected).cloned().into_iter().collect()
        } else {
            self.rows
                .iter()
                .filter(|r| self.marked.contains(&r.path))
                .cloned()
                .collect()
        };
        if targets.is_empty() {
            return;
        }
        if let Some(err) = targets
            .iter()
            .find_map(|t| ops::check_deletable(&t.path).err())
        {
            self.message = Some(err.into());
            cx.notify();
            return;
        }
        self.confirm = Some(PendingDelete {
            targets,
            mode,
            confirmed_once: false,
        });
        cx.notify();
    }

    fn confirm_no(&mut self, _: &ConfirmNo, _: &mut Window, cx: &mut Context<Self>) {
        self.confirm = None;
        cx.notify();
    }

    fn confirm_yes(&mut self, _: &ConfirmYes, _: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self.confirm.as_mut() else {
            return;
        };
        // Permanent delete needs a second confirmation.
        if pending.mode == DeleteMode::Permanent && !pending.confirmed_once {
            pending.confirmed_once = true;
            cx.notify();
            return;
        }
        let pending = self.confirm.take().unwrap();
        // Ancestor scans could write back listings that still hold the
        // deleted items; stop them (opening those folders rescans).
        for job in self.background.drain(..) {
            job.cancel();
        }
        let mode = pending.mode;
        let paths: Vec<PathBuf> = pending.targets.iter().map(|t| t.path.clone()).collect();
        self.message = Some(format!("Deleting {} item(s)…", paths.len()).into());
        self.deleting = Some(cx.spawn(async move |this, cx| {
            let results = cx
                .background_spawn(async move {
                    paths
                        .into_iter()
                        .map(|p| {
                            let r = ops::delete(&p, mode);
                            (p, r)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            this.update(cx, |this, cx| this.finish_delete(pending, results, cx))
                .ok();
        }));
        cx.notify();
    }

    fn finish_delete(
        &mut self,
        pending: PendingDelete,
        results: Vec<(PathBuf, Result<(), String>)>,
        cx: &mut Context<Self>,
    ) {
        self.deleting = None;
        let mut freed = 0;
        let mut done = 0;
        let mut first_error = None;
        let mut failed = 0;
        for (path, result) in &results {
            match result {
                Ok(()) => {
                    done += 1;
                    freed += pending
                        .targets
                        .iter()
                        .find(|t| &t.path == path)
                        .and_then(|t| t.size)
                        .unwrap_or(0);
                    self.cache.remove_entry(path);
                    self.marked.remove(path);
                }
                Err(err) => {
                    failed += 1;
                    first_error.get_or_insert_with(|| err.clone());
                    // A folder may be partly gone: its sizes are stale.
                    if path.exists() {
                        self.cache.invalidate(path);
                    } else {
                        self.cache.remove_entry(path);
                    }
                }
            }
        }
        let verb = match pending.mode {
            DeleteMode::Trash => "Moved to Trash",
            DeleteMode::Permanent => "Deleted",
        };
        self.update_volume();
        let mut msg = format!("{verb}: {} item(s), {}", done, format_bytes(freed));
        if let Some(err) = first_error {
            msg.push_str(&format!(" · {failed} failed: {err}"));
        }

        if let Some(dir) = self.current_dir().map(Path::to_path_buf)
            && self.cache.get(&dir).is_none()
        {
            // The listing was invalidated by a failure: rescan it.
            let selected = self.rows.get(self.selected).map(|r| r.path.clone());
            self.navigate(Location::Dir(dir), selected);
        } else {
            self.refresh();
        }
        self.message = Some(msg.into());
        cx.notify();
    }

    fn render_confirm(&self, pending: &PendingDelete, colors: &Colors) -> impl IntoElement {
        const SHOWN: usize = 8;
        let total: u64 = pending.targets.iter().filter_map(|t| t.size).sum();
        let n = pending.targets.len();
        let title = match (pending.mode, pending.confirmed_once) {
            (DeleteMode::Trash, _) => format!("Move {n} item(s) to Trash?"),
            (DeleteMode::Permanent, false) => format!("Permanently delete {n} item(s)?"),
            (DeleteMode::Permanent, true) => "This cannot be undone. Really delete?".to_string(),
        };
        let hint = match (pending.mode, pending.confirmed_once) {
            (DeleteMode::Permanent, false) => "y: continue · n / Esc: cancel",
            (DeleteMode::Permanent, true) => "y: delete permanently · n / Esc: cancel",
            _ => "y / Enter: move to Trash · n / Esc: cancel",
        };
        let danger = rgb(0xe5534b);
        div()
            .absolute()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::rgba(0x00000066))
            .child(
                div()
                    .w(px(560.))
                    .p_4()
                    .rounded_lg()
                    .border_1()
                    .border_color(if pending.mode == DeleteMode::Permanent {
                        danger
                    } else {
                        colors.border
                    })
                    .bg(colors.background)
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .when(pending.mode == DeleteMode::Permanent, |d| {
                                d.text_color(danger)
                            })
                            .child(title),
                    )
                    .children(pending.targets.iter().take(SHOWN).map(|t| {
                        let mut name = t.path.display().to_string();
                        if t.kind.is_some_and(EntryKind::is_container) {
                            name.push(std::path::MAIN_SEPARATOR);
                        }
                        let detail = match (t.size, t.items) {
                            (Some(s), 0) => format_bytes(s),
                            (Some(s), i) => {
                                format!("{} · {} items", format_bytes(s), format_count(i))
                            }
                            (None, _) => String::new(),
                        };
                        div()
                            .flex()
                            .gap_3()
                            .child(
                                div()
                                    .flex_1()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .font_family(MONO)
                                    .child(name),
                            )
                            .child(div().text_color(colors.disabled).child(detail))
                    }))
                    .when(n > SHOWN, |d| {
                        d.child(
                            div()
                                .text_color(colors.disabled)
                                .child(format!("… and {} more", n - SHOWN)),
                        )
                    })
                    .child(
                        div()
                            .pt_2()
                            .flex()
                            .child(
                                div()
                                    .flex_1()
                                    .child(format!("Total {}", format_bytes(total))),
                            )
                            .child(div().text_color(colors.disabled).child(hint)),
                    ),
            )
    }

    /// Digits before a motion form a vim count ("5j", "12G").
    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        if ks.modifiers.control || ks.modifiers.alt || ks.modifiers.platform {
            return;
        }
        if let Some(d) = ks.key.chars().next().and_then(|c| c.to_digit(10))
            && ks.key.len() == 1
            && (d != 0 || self.count.is_some())
        {
            let n = self
                .count
                .unwrap_or(0)
                .saturating_mul(10)
                .saturating_add(d as usize);
            self.count = Some(n.min(1_000_000));
            cx.stop_propagation();
            cx.notify();
        }
    }

    // ---- rendering ---------------------------------------------------------

    fn header_text(&self) -> SharedString {
        match &self.location {
            Location::Roots => "Locations".into(),
            Location::Dir(p) => p.display().to_string().into(),
        }
    }

    fn status_text(&self) -> SharedString {
        if !self.marked.is_empty() {
            let size: u64 = self
                .rows
                .iter()
                .filter(|r| self.marked.contains(&r.path))
                .filter_map(|r| r.size)
                .sum();
            return format!(
                "{} marked · {} · dd: Trash · D: delete permanently · Esc: clear",
                self.marked.len(),
                format_bytes(size)
            )
            .into();
        }
        if let Some(msg) = &self.message {
            return msg.clone();
        }
        match &self.location {
            Location::Roots => format!("{} locations", self.rows.len()).into(),
            Location::Dir(_) => {
                if let Some(job) = &self.job {
                    format!(
                        "Scanning… {} items · {:.1}s",
                        format_count(job.scanned()),
                        job.elapsed().as_secs_f32()
                    )
                    .into()
                } else {
                    let total: u64 = self.rows.iter().filter_map(|r| r.size).sum();
                    let items: u64 = self.rows.iter().map(|r| 1 + r.items).sum();
                    let errors: u64 = self.rows.iter().map(|r| r.errors).sum();
                    let mut s = format!(
                        "Total {} · {} items",
                        format_bytes(total),
                        format_count(items)
                    );
                    if errors > 0 {
                        s.push_str(&format!(" · {} unreadable", format_count(errors)));
                    }
                    s.into()
                }
            }
        }
    }

    fn render_help(&self, colors: &Colors) -> impl IntoElement {
        div()
            .absolute()
            .top(px(48.))
            .right(px(24.))
            .w(px(420.))
            .p_4()
            .rounded_lg()
            .border_1()
            .border_color(colors.border)
            .bg(colors.container)
            .shadow_lg()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().font_weight(FontWeight::SEMIBOLD).pb_2().child("Keys"))
            .children(HELP.iter().map(|(k, v)| {
                div()
                    .flex()
                    .child(div().w(px(140.)).font_family(MONO).child(*k))
                    .child(div().text_color(colors.disabled).child(*v))
            }))
    }
}

/// Bar color by share of the folder: the biggest items stand out.
fn bar_color(share: f32) -> Rgba {
    if share >= 0.5 {
        rgb(0xe5534b)
    } else if share >= 0.2 {
        rgb(0xd29922)
    } else {
        rgb(0x3b82f6)
    }
}

impl Render for DiskSweeper {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = Colors::for_appearance(window);
        let rows = Arc::new(self.rows.clone());
        let selected = self.selected;
        let total: u64 = rows.iter().filter_map(|r| r.size).sum();
        let max = rows.iter().filter_map(|r| r.size).max().unwrap_or(0);
        let in_roots = self.location == Location::Roots;
        let marked = Arc::new(self.marked.clone());
        let sort_label = match self.sort {
            SortBy::Size => "size ↓",
            SortBy::Name => "name",
        };

        let list = uniform_list(
            "entries",
            rows.len(),
            cx.processor(move |_this, range: std::ops::Range<usize>, window, cx| {
                let colors = Colors::for_appearance(window);
                range
                    .map(|ix| {
                        let row = &rows[ix];
                        let is_sel = ix == selected;
                        let is_marked = marked.contains(&row.path);
                        let share = match row.size {
                            Some(s) if total > 0 => s as f32 / total as f32,
                            _ => 0.,
                        };
                        let fill = row.fill.unwrap_or(match row.size {
                            Some(s) if max > 0 => s as f32 / max as f32,
                            _ => 0.,
                        });
                        let size_text: SharedString = match row.size {
                            Some(s) => format_bytes(s).into(),
                            None if row.kind == Some(EntryKind::Skipped) => "skipped".into(),
                            None => "".into(),
                        };
                        let mut name = row.name.to_string();
                        if row.kind.is_some_and(EntryKind::is_container) {
                            name.push(std::path::MAIN_SEPARATOR);
                        }
                        if row.kind == Some(EntryKind::Symlink) {
                            name.push_str(" →");
                        }
                        let flags = format!(
                            "{}{}",
                            if row.complete { "" } else { " …" },
                            if row.errors > 0 { " !" } else { "" }
                        );
                        let trailing: SharedString = if let Some(d) = &row.detail {
                            d.clone()
                        } else if row.items > 0 {
                            format!("{} items", format_count(row.items)).into()
                        } else {
                            "".into()
                        };
                        let text = if is_sel {
                            colors.selected_text
                        } else {
                            colors.text
                        };
                        let quiet = if is_sel {
                            colors.selected_text
                        } else {
                            colors.disabled
                        };
                        div()
                            .id(ix)
                            .w_full()
                            .h(px(ROW_HEIGHT))
                            .px_3()
                            .flex()
                            .items_center()
                            .gap_3()
                            .text_color(text)
                            .when(is_sel, |d| d.bg(colors.selected))
                            .when(!is_sel, |d| d.hover(|s| s.bg(colors.container)))
                            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                                this.selected = ix;
                                this.follow = true;
                                if ev.click_count() >= 2 {
                                    this.open_selected(cx);
                                }
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .w(px(10.))
                                    .text_color(rgb(0xd29922))
                                    .font_weight(FontWeight::BOLD)
                                    .child(if is_marked { "*" } else { "" }),
                            )
                            .child(
                                div()
                                    .w(px(110.))
                                    .h(px(10.))
                                    .rounded_sm()
                                    .bg(colors.separator)
                                    .child(
                                        div()
                                            .h_full()
                                            .rounded_sm()
                                            .w(relative(fill.clamp(0., 1.)))
                                            .bg(bar_color(if in_roots { fill } else { share })),
                                    ),
                            )
                            .child(
                                div()
                                    .w(px(90.))
                                    .flex()
                                    .justify_end()
                                    .font_family(MONO)
                                    .child(size_text),
                            )
                            .child(
                                div()
                                    .w(px(52.))
                                    .flex()
                                    .justify_end()
                                    .font_family(MONO)
                                    .text_color(quiet)
                                    .child(if in_roots || row.size.is_none() {
                                        String::new()
                                    } else {
                                        format!("{:.1}%", share * 100.)
                                    }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(format!("{name}{flags}")),
                            )
                            .child(div().text_color(quiet).font_family(MONO).child(trailing))
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .flex_1()
        .min_h_0();

        let count_text: SharedString = self.count.map(|n| n.to_string()).unwrap_or_default().into();

        div()
            .id("disk-sweeper")
            .key_context(if self.confirm.is_some() {
                CONFIRM_CONTEXT
            } else {
                CONTEXT
            })
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_prev))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::half_page_down))
            .on_action(cx.listener(Self::half_page_up))
            .on_action(cx.listener(Self::page_down))
            .on_action(cx.listener(Self::page_up))
            .on_action(cx.listener(Self::screen_top))
            .on_action(cx.listener(Self::screen_middle))
            .on_action(cx.listener(Self::screen_bottom))
            .on_action(cx.listener(Self::open))
            .on_action(cx.listener(Self::back))
            .on_action(cx.listener(Self::rescan))
            .on_action(cx.listener(Self::toggle_sort))
            .on_action(cx.listener(Self::go_home))
            .on_action(cx.listener(Self::toggle_help))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::quit))
            .on_action(cx.listener(Self::toggle_mark))
            .on_action(cx.listener(Self::delete_to_trash))
            .on_action(cx.listener(Self::delete_permanently))
            .on_action(cx.listener(Self::confirm_yes))
            .on_action(cx.listener(Self::confirm_no))
            .on_key_down(cx.listener(Self::key_down))
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(colors.background)
            .text_color(colors.text)
            .text_sm()
            .child(
                div()
                    .px_3()
                    .py_2()
                    .flex()
                    .items_center()
                    .gap_3()
                    .border_b_1()
                    .border_color(colors.border)
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Disk Sweeper"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .font_family(MONO)
                            .child(self.header_text()),
                    )
                    .when_some(self.volume, |d, (total, free)| {
                        let used = total.saturating_sub(free) as f32 / total as f32;
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .flex_none()
                                .text_color(colors.disabled)
                                .child(
                                    div()
                                        .w(px(80.))
                                        .h(px(6.))
                                        .rounded_sm()
                                        .bg(colors.border)
                                        .child(
                                            div()
                                                .h_full()
                                                .rounded_sm()
                                                .w(relative(used))
                                                .bg(bar_color(used)),
                                        ),
                                )
                                .child(format!(
                                    "{} free of {}",
                                    format_bytes(free),
                                    format_bytes(total)
                                )),
                        )
                    }),
            )
            .child(list)
            .when(self.rows.is_empty(), |d| {
                d.child(
                    div()
                        .flex_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(colors.disabled)
                        .child(if self.job.is_some() {
                            "Listing…"
                        } else {
                            "Empty"
                        }),
                )
            })
            .child(
                div()
                    .px_3()
                    .py_1()
                    .flex()
                    .gap_3()
                    .border_t_1()
                    .border_color(colors.border)
                    .text_color(colors.disabled)
                    .child(div().flex_1().child(self.status_text()))
                    .when(!in_roots, |d| d.child(format!("sort: {sort_label}")))
                    .child(
                        div()
                            .font_family(MONO)
                            .text_color(colors.text)
                            .child(count_text),
                    )
                    .child("j/k move · l open · h up · dd delete · ? help"),
            )
            .when(self.show_help, |d| d.child(self.render_help(&colors)))
            .when_some(self.confirm.as_ref(), |d, pending| {
                d.child(self.render_confirm(pending, &colors))
            })
    }
}
