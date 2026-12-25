//! Timeline tab: recently modified files from every indexed folder, grouped
//! into Today / Yesterday / This week. The same list shows the largest
//! files under a folder (`Shift+L`), and groups of duplicate files
//! (`Shift+U`), what is in the Recycle Bin, and cleanup suggestions.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use crossbeam_channel::Receiver;
use ferrite_core::bin;
use ferrite_core::cleanup;
use ferrite_index::dupes::{self, Group, Progress};

use egui::{Align2, Rect, ScrollArea, Sense, Ui, UiBuilder, pos2, vec2};
use ferrite_core::format::{format_count, format_size};
use ferrite_core::time::{Period, period, short_time};
use ferrite_index::service::{Found, IndexHandle};

use crate::explorer::scroll_into_view;
use crate::finder;
use crate::theme;

const ROW_HEIGHT: f32 = 46.0;
/// Files asked for; the newest win.
const LIMIT: usize = 3000;
/// Files in the largest-files list.
pub const LARGEST: usize = 1000;

/// What the list shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Recent,
    /// The biggest files under `dir`, filtered by `query`.
    Largest {
        dir: PathBuf,
        query: String,
        /// The folder is outside the index and was walked.
        walked: bool,
    },
    /// Files under `dir` with identical contents, grouped.
    Duplicates { dir: PathBuf },
    /// The system trash.
    RecycleBin,
    /// Safe-to-delete data under `dir`, grouped by rule.
    Cleanup { dir: PathBuf },
}

/// A Recycle Bin job's outcome: toast text, `Err` for errors.
type BinDone = Result<String, String>;

/// One line of the list: a group header or a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    Header(Period, usize),
    /// A group of duplicates: its index in `TimelineView::groups`.
    Group(usize),
    File(usize),
}

/// A duplicate search running on its own thread; dropping it cancels it.
struct DupesJob {
    cancel: Arc<AtomicBool>,
    progress: Arc<Progress>,
    rx: Receiver<Vec<Group>>,
}

impl Drop for DupesJob {
    fn drop(&mut self) {
        self.cancel.store(true, Relaxed);
    }
}

/// A cleanup scan on its own thread; dropping it cancels it.
struct CleanupJob {
    cancel: Arc<AtomicBool>,
    rx: Receiver<Vec<cleanup::Group>>,
}

impl Drop for CleanupJob {
    fn drop(&mut self) {
        self.cancel.store(true, Relaxed);
    }
}

/// Which copy of each duplicate group to keep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    Oldest,
    Newest,
}

/// Group headers interleaved with files, which must be newest first.
pub fn lines(files: &[Found], today_start: i64) -> Vec<Line> {
    let mut out = Vec::new();
    let mut current = None;
    for (i, f) in files.iter().enumerate() {
        let Some(p) = period(f.modified, today_start) else {
            continue;
        };
        if current != Some(p) {
            current = Some(p);
            let count = files[i..]
                .iter()
                .take_while(|g| period(g.modified, today_start) == Some(p))
                .count();
            out.push(Line::Header(p, count));
        }
        out.push(Line::File(i));
    }
    out
}

#[derive(Default)]
pub struct TimelineView {
    pub files: Vec<Found>,
    lines: Vec<Line>,
    waiting: Option<u64>,
    today_start: i64,
    /// Index into `lines`, always a file line when there is one.
    selected: usize,
    scroll_to_selected: bool,
    scroll_offset: f32,
    pub loaded: bool,
    pub mode: Mode,
    dupes: Option<DupesJob>,
    /// Duplicates mode: the size of each group's files, and the group of
    /// each entry of `files` (files of a group are next to each other).
    groups: Vec<u64>,
    group_of: Vec<usize>,
    /// Recycle Bin mode: the item behind each entry of `files`.
    bin_items: Vec<bin::Item>,
    bin_list: Option<Receiver<Result<Vec<bin::Item>, String>>>,
    bin_error: Option<String>,
    bin_job: Option<Receiver<BinDone>>,
    /// Cleanup mode: the rules, the running scan and each group's
    /// `(title, why)`.
    cleanup_rules: Vec<cleanup::Rule>,
    cleanup_job: Option<CleanupJob>,
    group_titles: Vec<(String, String)>,
}

impl TimelineView {
    /// The largest files under `dir`.
    pub fn largest(dir: PathBuf) -> Self {
        Self {
            mode: Mode::Largest {
                dir,
                query: String::new(),
                walked: false,
            },
            ..Self::default()
        }
    }

    /// Duplicate files under `dir`.
    pub fn duplicates(dir: PathBuf) -> Self {
        Self {
            mode: Mode::Duplicates { dir },
            ..Self::default()
        }
    }

    /// What is in the Recycle Bin.
    pub fn recycle_bin() -> Self {
        Self {
            mode: Mode::RecycleBin,
            ..Self::default()
        }
    }

    /// Cleanup suggestions under `dir`, found with `rules`.
    pub fn cleanup(dir: PathBuf, rules: Vec<cleanup::Rule>) -> Self {
        Self {
            mode: Mode::Cleanup { dir },
            cleanup_rules: rules,
            ..Self::default()
        }
    }

    pub fn is_cleanup(&self) -> bool {
        matches!(self.mode, Mode::Cleanup { .. })
    }

    /// Starts (once) the cleanup scan on a thread.
    fn start_cleanup(&mut self) {
        let Mode::Cleanup { dir } = &self.mode else {
            return;
        };
        if self.cleanup_job.is_some() || self.loaded {
            return;
        }
        let (tx, rx) = crossbeam_channel::bounded(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let (dir, c, rules) = (dir.clone(), Arc::clone(&cancel), self.cleanup_rules.clone());
        let spawned = std::thread::Builder::new()
            .name("ferrite-cleanup".into())
            .spawn(move || {
                let now = std::time::SystemTime::now();
                let _ = tx.send(cleanup::scan(&dir, &rules, now, &|| c.load(Relaxed)));
            });
        if spawned.is_ok() {
            self.cleanup_job = Some(CleanupJob { cancel, rx });
        }
    }

    /// Every item in the selected item's group (cleanup and duplicates).
    pub fn group_paths(&self) -> Vec<PathBuf> {
        let Some(Line::File(i)) = self.lines.get(self.selected) else {
            return Vec::new();
        };
        let g = self.group_of.get(*i).copied();
        self.files
            .iter()
            .zip(&self.group_of)
            .filter(|(_, x)| Some(**x) == g)
            .map(|(f, _)| f.path.clone())
            .collect()
    }

    /// The tab's title.
    pub fn title(&self) -> &'static str {
        match self.mode {
            Mode::Recent => "Timeline",
            Mode::Largest { .. } => "Largest files",
            Mode::Duplicates { .. } => "Duplicates",
            Mode::RecycleBin => "Recycle Bin",
            Mode::Cleanup { .. } => "Clean up",
        }
    }

    /// True for views that work without the file index.
    pub fn needs_index(&self) -> bool {
        matches!(self.mode, Mode::Recent | Mode::Largest { .. })
    }

    pub fn is_bin(&self) -> bool {
        self.mode == Mode::RecycleBin
    }

    /// Lists the Recycle Bin again, on a thread.
    pub fn refresh_bin(&mut self) {
        if !self.is_bin() || self.bin_list.is_some() {
            return;
        }
        let (tx, rx) = crossbeam_channel::bounded(1);
        let spawned = std::thread::Builder::new()
            .name("ferrite-bin".into())
            .spawn(move || {
                let _ = tx.send(bin::list());
            });
        if spawned.is_ok() {
            self.bin_list = Some(rx);
        }
    }

    /// Shows a listing of the Recycle Bin.
    pub fn receive_bin(&mut self, found: Result<Vec<bin::Item>, String>) {
        self.loaded = true;
        let keep = self.selected_path();
        let items = match found {
            Ok(items) => {
                self.bin_error = None;
                items
            }
            Err(e) => {
                self.bin_error = Some(e);
                Vec::new()
            }
        };
        self.files = items
            .iter()
            .map(|i| {
                let mut f = found_file(i.original_path(), i.size.unwrap_or(0), i.deleted);
                f.is_dir = i.is_dir();
                f
            })
            .collect();
        self.bin_items = items;
        self.lines = self.make_lines();
        self.selected = keep
            .and_then(|p| self.files.iter().position(|f| f.path == p))
            .unwrap_or(0);
    }

    /// The selected Recycle Bin item.
    pub fn selected_bin_item(&self) -> Option<bin::Item> {
        match self.lines.get(self.selected) {
            Some(Line::File(i)) => self.bin_items.get(*i).cloned(),
            _ => None,
        }
    }

    pub fn bin_items(&self) -> &[bin::Item] {
        &self.bin_items
    }

    /// Restores (or with `restore` false, deletes for good) `items` on a
    /// thread; the list drops them now and is read again when done.
    pub fn run_bin(&mut self, items: Vec<bin::Item>, restore: bool) {
        if items.is_empty() || self.bin_job.is_some() {
            return;
        }
        let gone: Vec<PathBuf> = items.iter().map(bin::Item::original_path).collect();
        let keep: Vec<bool> = self.files.iter().map(|f| !gone.contains(&f.path)).collect();
        let mut k = keep.iter();
        self.files.retain(|_| *k.next().unwrap_or(&true));
        let mut k = keep.iter();
        self.bin_items.retain(|_| *k.next().unwrap_or(&true));
        self.lines = self.make_lines();
        self.selected = self.selected.min(self.lines.len().saturating_sub(1));
        let (tx, rx) = crossbeam_channel::bounded(1);
        let spawned = std::thread::Builder::new()
            .name("ferrite-bin-job".into())
            .spawn(move || {
                let n = format_count(items.len(), "item", "items");
                let result = if restore {
                    bin::restore(items).map(|()| format!("Restored {n}"))
                } else {
                    bin::purge(items).map(|()| format!("Deleted {n} for good"))
                };
                let _ = tx.send(result);
            });
        if spawned.is_ok() {
            self.bin_job = Some(rx);
        }
    }

    /// Takes finished Recycle Bin work: the new listing, and a restore or
    /// delete's outcome to show.
    pub fn pump_bin(&mut self) -> Option<BinDone> {
        if let Some(found) = self.bin_list.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.bin_list = None;
            self.receive_bin(found);
        }
        let done = self.bin_job.as_ref().and_then(|rx| rx.try_recv().ok())?;
        self.bin_job = None;
        self.refresh_bin();
        Some(done)
    }

    /// True while the bin is being read or changed.
    pub fn bin_busy(&self) -> bool {
        self.bin_list.is_some() || self.bin_job.is_some()
    }

    /// Starts (once) the duplicate search on a thread.
    fn start_dupes(&mut self) {
        let Mode::Duplicates { dir } = &self.mode else {
            return;
        };
        if self.dupes.is_some() || self.loaded {
            return;
        }
        let (tx, rx) = crossbeam_channel::bounded(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Progress::default());
        let (dir, c, p) = (dir.clone(), Arc::clone(&cancel), Arc::clone(&progress));
        let spawned = std::thread::Builder::new()
            .name("ferrite-dupes".into())
            .spawn(move || {
                let groups = dupes::find(&dir, dupes::MIN_SIZE, &|| c.load(Relaxed), &p);
                let _ = tx.send(groups);
            });
        if spawned.is_ok() {
            self.dupes = Some(DupesJob {
                cancel,
                progress,
                rx,
            });
        }
    }

    /// Takes the duplicate groups (or cleanup suggestions) once found;
    /// true while still searching.
    pub fn pump_dupes(&mut self) -> bool {
        if let Some(job) = &self.cleanup_job {
            let Ok(found) = job.rx.try_recv() else {
                return true;
            };
            self.cleanup_job = None;
            self.receive_cleanup(found);
            return false;
        }
        let Some(job) = &self.dupes else {
            return false;
        };
        let Ok(found) = job.rx.try_recv() else {
            return true;
        };
        self.dupes = None;
        self.loaded = true;
        self.files.clear();
        self.groups.clear();
        self.group_of.clear();
        for (g, group) in found.into_iter().enumerate() {
            self.groups.push(group.size);
            for copy in group.copies {
                self.files
                    .push(found_file(copy.path, group.size, copy.modified));
                self.group_of.push(g);
            }
        }
        self.lines = self.make_lines();
        self.selected = self.first_file().unwrap_or(0);
        false
    }

    /// Shows cleanup suggestions.
    pub fn receive_cleanup(&mut self, found: Vec<cleanup::Group>) {
        self.loaded = true;
        self.files.clear();
        self.groups.clear();
        self.group_of.clear();
        self.group_titles.clear();
        for (g, group) in found.into_iter().enumerate() {
            self.groups.push(group.size());
            self.group_titles.push((group.title, group.why));
            for item in group.items {
                let mut f = found_file(item.path, item.size, item.modified);
                f.is_dir = item.is_dir;
                self.files.push(f);
                self.group_of.push(g);
            }
        }
        self.lines = self.make_lines();
        self.selected = self.first_file().unwrap_or(0);
    }

    /// The copies to trash: in the selected file's group all but it
    /// (`None`), or in every group all but the oldest or newest.
    pub fn extra_copies(&self, keep: Option<Keep>) -> Vec<PathBuf> {
        if !matches!(self.mode, Mode::Duplicates { .. }) {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut start = 0;
        while start < self.files.len() {
            let g = self.group_of[start];
            let end = start
                + self.group_of[start..]
                    .iter()
                    .take_while(|&&x| x == g)
                    .count();
            let members = start..end;
            let kept = match keep {
                // Files of a group are sorted oldest first.
                Some(Keep::Oldest) => Some(start),
                Some(Keep::Newest) => Some(end - 1),
                None => match self.lines.get(self.selected) {
                    Some(Line::File(i)) if members.contains(i) => Some(*i),
                    _ => None,
                },
            };
            if let Some(kept) = kept {
                out.extend(
                    members
                        .filter(|&i| i != kept)
                        .map(|i| self.files[i].path.clone()),
                );
            }
            start = end;
        }
        out
    }

    /// Asks the index for this week's files, or the largest ones.
    pub fn request(&mut self, index: Option<&mut IndexHandle>, today_start: i64) {
        self.today_start = today_start;
        if self.is_bin() {
            return self.refresh_bin();
        }
        let Some(index) = index else {
            self.start_dupes();
            self.start_cleanup();
            return;
        };
        self.waiting = Some(match &self.mode {
            Mode::Recent => index.recent(today_start - 6 * 24 * 3600, LIMIT),
            Mode::Largest { dir, query, .. } => index.largest(dir, query, LARGEST, None),
            Mode::Duplicates { .. } => return self.start_dupes(),
            Mode::Cleanup { .. } => return self.start_cleanup(),
            Mode::RecycleBin => return,
        });
    }

    /// The filter of the largest-files list (text and chips such as
    /// `ext:mp4`); ask again with [`Self::request`].
    pub fn set_query(&mut self, text: &str) {
        if let Mode::Largest { query, .. } = &mut self.mode {
            *query = text.trim().to_owned();
        }
    }

    pub fn query(&self) -> Option<&str> {
        match &self.mode {
            Mode::Largest { query, .. } => Some(query),
            Mode::Recent | Mode::Duplicates { .. } | Mode::RecycleBin | Mode::Cleanup { .. } => {
                None
            }
        }
    }

    /// The largest files arrived.
    pub fn receive_largest(&mut self, id: u64, files: Vec<Found>, walked: bool) {
        if let Mode::Largest { walked: w, .. } = &mut self.mode {
            *w = walked;
        }
        self.receive(id, files);
    }

    /// Drops `path` from the list (it was trashed).
    pub fn remove(&mut self, path: &Path) {
        let keep = self.selected;
        if self.group_of.len() == self.files.len() && !self.group_of.is_empty() {
            // Duplicates: drop the file, then groups left with one copy
            // (cleanup groups go when empty).
            let min = if self.is_cleanup() { 1 } else { 2 };
            let pairs = std::mem::take(&mut self.files)
                .into_iter()
                .zip(std::mem::take(&mut self.group_of))
                .filter(|(f, _)| f.path != path)
                .collect::<Vec<_>>();
            let count = |g: usize| pairs.iter().filter(|(_, x)| *x == g).count();
            (self.files, self.group_of) = pairs
                .iter()
                .filter(|(_, g)| count(*g) >= min)
                .cloned()
                .unzip();
        } else {
            self.files.retain(|f| f.path != path);
        }
        self.lines = self.make_lines();
        self.selected = keep.min(self.lines.len().saturating_sub(1));
    }

    fn make_lines(&self) -> Vec<Line> {
        match self.mode {
            Mode::Recent => lines(&self.files, self.today_start),
            Mode::Largest { .. } | Mode::RecycleBin => {
                (0..self.files.len()).map(Line::File).collect()
            }
            Mode::Duplicates { .. } | Mode::Cleanup { .. } => {
                let mut out = Vec::new();
                for (i, &g) in self.group_of.iter().enumerate() {
                    if i == 0 || self.group_of[i - 1] != g {
                        out.push(Line::Group(g));
                    }
                    out.push(Line::File(i));
                }
                out
            }
        }
    }

    pub fn receive(&mut self, id: u64, files: Vec<Found>) {
        if self.waiting != Some(id) {
            return;
        }
        let keep = self.selected_path();
        self.waiting = None;
        self.loaded = true;
        self.files = files;
        self.lines = self.make_lines();
        self.selected = keep
            .and_then(|p| {
                self.lines
                    .iter()
                    .position(|l| matches!(l, Line::File(i) if self.files[*i].path == p))
            })
            .or_else(|| self.first_file())
            .unwrap_or(0);
    }

    fn first_file(&self) -> Option<usize> {
        self.lines.iter().position(|l| matches!(l, Line::File(_)))
    }

    pub fn selected_path(&self) -> Option<PathBuf> {
        match self.lines.get(self.selected) {
            Some(Line::File(i)) => Some(self.files[*i].path.clone()),
            _ => None,
        }
    }

    /// Moves by `delta` files, skipping headers, clamped.
    pub fn move_by(&mut self, delta: isize) {
        let files: Vec<usize> = (0..self.lines.len())
            .filter(|&l| matches!(self.lines[l], Line::File(_)))
            .collect();
        let Some(pos) = files
            .iter()
            .position(|&l| l == self.selected)
            .or((!files.is_empty()).then_some(0))
        else {
            return;
        };
        let next = (pos as isize)
            .saturating_add(delta)
            .clamp(0, files.len() as isize - 1);
        self.selected = files[next as usize];
        self.scroll_to_selected = true;
    }

    pub fn status(&self) -> String {
        if let Mode::Duplicates { dir } = &self.mode {
            return self.dupes_status(dir);
        }
        if self.is_bin() {
            return self.bin_status();
        }
        if let Mode::Cleanup { dir } = &self.mode {
            if self.cleanup_job.is_some() {
                return format!("Looking for things safe to delete in {}…", dir.display());
            }
            let total: u64 = self.files.iter().map(|f| f.size).sum();
            return format!(
                "{} · {} can go   ·   Del trashes · Shift+X trashes the whole group · Ctrl+Z undoes · Esc closes",
                format_count(self.group_count(), "group", "groups"),
                format_size(total)
            );
        }
        if let Mode::Largest { dir, query, walked } = &self.mode {
            if !self.loaded {
                return format!("Finding the largest files in {}…", dir.display());
            }
            let total: u64 = self.files.iter().map(|f| f.size).sum();
            let filter = if query.is_empty() {
                String::new()
            } else {
                format!(" matching {query}")
            };
            let source = if *walked {
                " (walked: not indexed)"
            } else {
                ""
            };
            return format!(
                "{}{filter} · {}{source}   ·   Enter reveals · Del trashes · Ctrl+F filters · Esc closes",
                format_count(self.files.len(), "largest file", "largest files"),
                format_size(total)
            );
        }
        if !self.loaded {
            return "Loading timeline…".to_owned();
        }
        format!(
            "{} changed this week   ·   Enter reveals   ·   Esc closes",
            format_count(self.files.len(), "file", "files")
        )
    }

    fn dupes_status(&self, dir: &Path) -> String {
        if let Some(job) = &self.dupes {
            let p = &job.progress;
            let (total, hashed) = (p.to_hash.load(Relaxed), p.hashed.load(Relaxed));
            let files = format_count(p.files.load(Relaxed) as usize, "file", "files");
            return if total == 0 {
                format!("Looking for duplicates in {}… {files}", dir.display())
            } else {
                format!(
                    "Comparing {files}… {} of {} read ({}%)   ·   Esc stops",
                    format_size(hashed.min(total)),
                    format_size(total),
                    hashed.min(total) * 100 / total
                )
            };
        }
        let mut sizes = Vec::new();
        for (i, &g) in self.group_of.iter().enumerate() {
            if i > 0 && self.group_of[i - 1] == g {
                sizes.push(self.groups[g]);
            }
        }
        format!(
            "{} · {} wasted   ·   Enter reveals · Del trashes · Shift+K keeps this copy · Esc closes",
            format_count(self.group_count(), "group", "groups"),
            format_size(sizes.iter().sum())
        )
    }

    fn bin_status(&self) -> String {
        if !self.loaded {
            return "Reading the Recycle Bin…".to_owned();
        }
        if let Some(e) = &self.bin_error {
            return e.clone();
        }
        let total: u64 = self.bin_items.iter().filter_map(|i| i.size).sum();
        let working = if self.bin_job.is_some() {
            "Working…   ·   "
        } else {
            ""
        };
        format!(
            "{working}{} · {}   ·   Enter restores · Del deletes for good · Esc closes",
            format_count(self.files.len(), "item", "items"),
            format_size(total)
        )
    }

    fn group_count(&self) -> usize {
        self.lines
            .iter()
            .filter(|l| matches!(l, Line::Group(_)))
            .count()
    }

    /// Draws the list in `rect`; returns a path to reveal (double click).
    pub fn ui(&mut self, ui: &mut Ui, rect: Rect, home: Option<&Path>) -> Option<PathBuf> {
        ui.painter().rect_filled(rect, 0, theme::panel());
        if self.bin_busy() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(150));
        }
        if self.pump_dupes() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(150));
        }
        let inner = rect.shrink2(vec2(theme::PREVIEW_PADDING, 10.0));
        let mut child = ui.new_child(UiBuilder::new().max_rect(inner));
        if self.lines.is_empty() {
            let text = match (&self.mode, self.loaded) {
                (_, false) => "Loading…",
                (Mode::Recent, true) => "Nothing changed in the indexed folders this week",
                (Mode::Largest { .. }, true) => "No files here",
                (Mode::Duplicates { .. }, true) => "No duplicate files here (1 KB or more)",
                (Mode::Cleanup { .. }, true) => "Nothing to clean up here",
                (Mode::RecycleBin, true) => self
                    .bin_error
                    .as_deref()
                    .unwrap_or("The Recycle Bin is empty"),
            };
            child.painter().text(
                inner.center(),
                Align2::CENTER_CENTER,
                text,
                theme::ui_font(theme::ROW_FONT_SIZE),
                theme::text_dim(),
            );
            return None;
        }
        let mut area = ScrollArea::vertical().auto_shrink([false, false]);
        if std::mem::take(&mut self.scroll_to_selected)
            && let Some(offset) = scroll_into_view(
                self.selected,
                ROW_HEIGHT,
                self.scroll_offset,
                inner.height(),
            )
        {
            area = area.vertical_scroll_offset(offset);
        }
        let mut reveal = None;
        let output = area.show_rows(&mut child, ROW_HEIGHT, self.lines.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for l in range {
                let sense = if matches!(self.lines[l], Line::File(_)) {
                    Sense::click()
                } else {
                    Sense::hover()
                };
                let (row, response) =
                    ui.allocate_exact_size(vec2(ui.available_width(), ROW_HEIGHT), sense);
                match self.lines[l] {
                    Line::Header(p, count) => paint_header(ui, row, p, count),
                    Line::Group(g) => {
                        let count = self.group_of.iter().filter(|&&x| x == g).count();
                        match self.group_titles.get(g) {
                            Some((title, why)) => {
                                let size: u64 = self
                                    .files
                                    .iter()
                                    .zip(&self.group_of)
                                    .filter(|(_, x)| **x == g)
                                    .map(|(f, _)| f.size)
                                    .sum();
                                paint_titled_group(ui, row, title, why, size, count);
                            }
                            None => paint_group(ui, row, self.groups[g], count),
                        }
                    }
                    Line::File(i) => {
                        paint_file(
                            ui,
                            row,
                            &self.files[i],
                            l == self.selected,
                            response.hovered(),
                            self.today_start,
                            home,
                        );
                        if response.clicked() {
                            self.selected = l;
                        }
                        if response.double_clicked() {
                            reveal = Some(self.files[i].path.clone());
                        }
                    }
                }
            }
        });
        self.scroll_offset = output.state.offset.y;
        reveal
    }
}

fn paint_header(ui: &Ui, row: Rect, p: Period, count: usize) {
    let painter = ui.painter();
    let y = row.bottom() - 12.0;
    let title = painter.text(
        pos2(row.left() + 6.0, y),
        Align2::LEFT_BOTTOM,
        p.title(),
        theme::ui_bold_font(theme::TITLE_FONT_SIZE + 1.0),
        theme::ember(),
    );
    painter.text(
        pos2(title.right() + 10.0, y),
        Align2::LEFT_BOTTOM,
        format_count(count, "file", "files"),
        theme::mono_font(theme::STATUS_FONT_SIZE - 1.0),
        theme::text_dim(),
    );
    painter.hline(
        (title.right() + 90.0)..=row.right(),
        y - 6.0,
        theme::divider(),
    );
}

fn paint_group(ui: &Ui, row: Rect, size: u64, count: usize) {
    let painter = ui.painter();
    let y = row.bottom() - 12.0;
    let title = painter.text(
        pos2(row.left() + 6.0, y),
        Align2::LEFT_BOTTOM,
        format!("{count} copies of {}", format_size(size)),
        theme::ui_bold_font(theme::TITLE_FONT_SIZE),
        theme::ember(),
    );
    let wasted = painter.text(
        pos2(title.right() + 10.0, y),
        Align2::LEFT_BOTTOM,
        format!("{} wasted", format_size(size * (count as u64 - 1))),
        theme::mono_font(theme::STATUS_FONT_SIZE - 1.0),
        theme::text_dim(),
    );
    painter.hline(
        (wasted.right() + 16.0)..=row.right(),
        y - 6.0,
        theme::divider(),
    );
}

fn paint_titled_group(ui: &Ui, row: Rect, title: &str, why: &str, size: u64, count: usize) {
    let painter = ui.painter();
    let y = row.bottom() - 12.0;
    let head = painter.text(
        pos2(row.left() + 6.0, y),
        Align2::LEFT_BOTTOM,
        title,
        theme::ui_bold_font(theme::TITLE_FONT_SIZE),
        theme::ember(),
    );
    let detail = painter.text(
        pos2(head.right() + 10.0, y),
        Align2::LEFT_BOTTOM,
        format!(
            "{} in {} · {why}",
            format_size(size),
            format_count(count, "item", "items")
        ),
        theme::mono_font(theme::STATUS_FONT_SIZE - 1.0),
        theme::text_dim(),
    );
    painter.hline(
        (detail.right() + 16.0).min(row.right())..=row.right(),
        y - 6.0,
        theme::divider(),
    );
}

fn found_file(path: PathBuf, size: u64, modified: i64) -> Found {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let parent = path
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    Found {
        path,
        name,
        parent,
        is_dir: false,
        size,
        modified,
        matched: Vec::new(),
    }
}

fn paint_file(
    ui: &Ui,
    row: Rect,
    f: &Found,
    selected: bool,
    hovered: bool,
    today_start: i64,
    home: Option<&Path>,
) {
    let painter = ui.painter();
    let pill = row.shrink2(vec2(0.0, 2.0));
    if selected {
        painter.rect_filled(pill, theme::ROW_RADIUS, theme::selection());
    } else if hovered {
        painter.rect_filled(pill, theme::ROW_RADIUS, theme::hover_fill());
    }
    finder::icon(painter, row.left() + 14.0, row.center().y, f.is_dir);
    let text_left = row.left() + 14.0 + theme::ROW_ICON_SIZE + 14.0;
    let time_w = 190.0;
    let name_w = ((row.width() - time_w) * 0.45).max(120.0);
    let name = painter.layout_job(finder::dim_line(
        &f.name,
        theme::ui_font(theme::ROW_FONT_SIZE),
        name_w,
    ));
    painter.galley(
        pos2(text_left, row.center().y - name.size().y / 2.0),
        name,
        theme::text(),
    );
    let parent_left = text_left + name_w + 16.0;
    let parent_w = row.right() - time_w - parent_left;
    let parent = painter.layout_job(finder::dim_line(
        &finder::tilde(&f.parent, home),
        theme::mono_font(theme::STATUS_FONT_SIZE - 1.0),
        parent_w,
    ));
    painter.galley(
        pos2(parent_left, row.center().y - parent.size().y / 2.0),
        parent,
        theme::text_dim(),
    );
    painter.text(
        pos2(row.right() - 14.0, row.center().y),
        Align2::RIGHT_CENTER,
        format!(
            "{}   {}",
            format_size(f.size),
            short_time(f.modified, today_start)
        ),
        theme::mono_font(theme::STATUS_FONT_SIZE - 1.0),
        theme::text_dim(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, modified: i64) -> Found {
        Found {
            path: PathBuf::from(format!("/x/{name}")),
            name: name.into(),
            parent: "/x".into(),
            is_dir: false,
            size: 1,
            modified,
            matched: Vec::new(),
        }
    }

    #[test]
    fn groups_files_under_headers_and_skips_headers_when_moving() {
        let day = 86_400;
        let today = 100 * day;
        let files = vec![
            file("a", today + 10),
            file("b", today + 5),
            file("c", today - 10),
            file("d", today - 3 * day),
            file("old", today - 30 * day),
        ];
        let got = lines(&files, today);
        assert_eq!(
            got,
            [
                Line::Header(Period::Today, 2),
                Line::File(0),
                Line::File(1),
                Line::Header(Period::Yesterday, 1),
                Line::File(2),
                Line::Header(Period::ThisWeek, 1),
                Line::File(3),
            ]
        );
        let mut view = TimelineView {
            today_start: today,
            waiting: Some(1),
            ..Default::default()
        };
        view.receive(1, files);
        assert_eq!(view.selected_path(), Some(PathBuf::from("/x/a")));
        view.move_by(2);
        assert_eq!(view.selected_path(), Some(PathBuf::from("/x/c")));
        view.move_by(10);
        assert_eq!(view.selected_path(), Some(PathBuf::from("/x/d")));
        view.move_by(-10);
        assert_eq!(view.selected_path(), Some(PathBuf::from("/x/a")));
    }

    #[test]
    fn duplicates_are_grouped_and_extra_copies_picked() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        for name in ["a1", "a2", "a3"] {
            std::fs::write(d.join(name), [1u8; 3000]).unwrap();
        }
        for name in ["b1", "b2"] {
            std::fs::write(d.join(name), [2u8; 2000]).unwrap();
        }
        let mut view = TimelineView::duplicates(d.to_path_buf());
        assert_eq!(view.title(), "Duplicates");
        assert!(!view.needs_index());
        view.request(None, 0);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while view.pump_dupes() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(view.lines.len(), 7);
        assert_eq!(view.lines[0], Line::Group(0));
        assert!(
            view.status().starts_with("2 groups · 7.8 KB wasted"),
            "{}",
            view.status()
        );
        assert_eq!(view.extra_copies(Some(Keep::Oldest)).len(), 3);
        view.move_by(1);
        let picked = view.selected_path().unwrap();
        let extra = view.extra_copies(None);
        assert_eq!(extra.len(), 2);
        assert!(!extra.contains(&picked));
        // Trashing down to one copy drops the group.
        view.remove(&d.join("b1"));
        assert_eq!(view.lines.len(), 4);
    }

    #[test]
    fn largest_mode_lists_files_without_headers_and_drops_trashed_ones() {
        let mut view = TimelineView::largest(PathBuf::from("/x"));
        assert_eq!(view.title(), "Largest files");
        view.waiting = Some(3);
        view.receive_largest(
            3,
            vec![file("big", 0), file("mid", 0), file("small", 0)],
            true,
        );
        assert_eq!(view.lines, [Line::File(0), Line::File(1), Line::File(2)]);
        assert!(
            view.status().contains("3 largest files"),
            "{}",
            view.status()
        );
        assert!(view.status().contains("walked"));
        view.move_by(1);
        view.remove(Path::new("/x/mid"));
        assert_eq!(view.selected_path(), Some(PathBuf::from("/x/small")));
        view.set_query(" ext:mp4 ");
        assert_eq!(view.query(), Some("ext:mp4"));
    }
}
