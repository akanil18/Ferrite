//! Miller-column explorer: state and navigation (no painting here; see
//! [`view`]).
//!
//! Three columns (parent, current, child) plus a file preview. Navigating
//! shifts columns instead of re-listing: going up turns the parent listing
//! into the current one, opening turns the child into the current one.

pub mod cache;
pub mod grouping;
pub mod preview_view;
pub mod view;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ferrite_core::entry::{Entry, SortKey, SortOrder, sort_entries_by};
use ferrite_core::history::History;
use ferrite_core::jobs::JobHandle;
use ferrite_core::listing::ListOptions;
use ferrite_core::listing::ListingMsg;
use ferrite_core::name_filter::NameFilter;
use ferrite_index::git::RepoStatus;
use ferrite_index::sizes::DirSizes;
use ferrite_preview::Preview;

use cache::{Cached, Key, PreviewCache};
use grouping::{GroupBy, Groups, ViewMode};

use crate::keymap::Action;
use crate::workers::{Command, Event, JobId, Workers};

/// Loading state of one column.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ColumnStatus {
    /// No folder (e.g. the parent of a drive root).
    #[default]
    Unused,
    Loading,
    /// Some rows are in; more are coming.
    Streaming,
    Ready,
    Failed(String),
}

/// One Miller column: a folder's entries and which one is selected.
#[derive(Debug, Default)]
pub struct Column {
    pub dir: Option<PathBuf>,
    pub entries: Vec<Entry>,
    pub selected: Option<usize>,
    pub status: ColumnStatus,
    /// Set when the selection moved and the view should bring it into view.
    pub scroll_to_selected: bool,
    /// Vertical scroll offset after the last frame (written by the view).
    pub scroll_offset: f32,
    job: Option<JobHandle>,
    /// Name to select once it shows up in the listing.
    want: Option<String>,
    /// The user picked the selection, so it survives the final sort.
    user_moved: bool,
    /// Re-listing in place: ignore chunks, swap entries on `Done`.
    reloading: bool,
    /// Row to fall back to if the wanted name disappeared (after a delete).
    fallback: Option<usize>,
    /// Entries the listing left out (hidden files).
    pub hidden: usize,
    /// Type-to-filter: `entries` holds only the matches.
    filter: Option<ColumnFilter>,
}

/// A filtered column's query and every entry of the folder.
#[derive(Debug)]
struct ColumnFilter {
    matcher: NameFilter,
    all: Vec<Entry>,
}

/// What a cached selection summary was computed from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SummaryKey {
    version: u64,
    entries: usize,
    /// Which size data was used (folder sizes arrive later).
    sizes: Option<usize>,
}

/// Clones of the entries `matcher` accepts, in order.
fn matching(entries: &[Entry], matcher: &NameFilter) -> Vec<Entry> {
    entries
        .iter()
        .filter(|e| matcher.matches(&e.name))
        .cloned()
        .collect()
}

impl Column {
    fn load(workers: &mut Workers, dir: PathBuf, want: Option<String>) -> Self {
        Self {
            job: Some(workers.list(dir.clone(), want.clone())),
            dir: Some(dir),
            status: ColumnStatus::Loading,
            want,
            scroll_to_selected: true,
            ..Self::default()
        }
    }

    fn job_id(&self) -> Option<JobId> {
        self.job.as_ref().map(JobHandle::id)
    }

    pub fn selected_entry(&self) -> Option<&Entry> {
        self.selected.and_then(|i| self.entries.get(i))
    }

    pub fn selected_path(&self) -> Option<PathBuf> {
        Some(self.dir.as_ref()?.join(&self.selected_entry()?.name))
    }

    pub fn is_loading(&self) -> bool {
        matches!(self.status, ColumnStatus::Loading | ColumnStatus::Streaming)
    }

    pub fn selected_name(&self) -> Option<&str> {
        self.selected_entry().map(|e| e.name.as_str())
    }

    fn position_of(&self, name: &str) -> Option<usize> {
        self.entries.iter().position(|e| e.name == name)
    }

    /// The filter query, if the column is filtered.
    pub fn filter(&self) -> Option<&NameFilter> {
        self.filter.as_ref().map(|f| &f.matcher)
    }

    /// Entries in the folder, filtered or not.
    pub fn total(&self) -> usize {
        self.filter
            .as_ref()
            .map_or(self.entries.len(), |f| f.all.len())
    }

    /// Shows only the entries matching `query` (all of them when it is
    /// blank), keeping the selection if it still matches. Typing more
    /// letters narrows the shown rows instead of scanning the folder again.
    /// Returns true if the selected entry changed.
    fn set_filter(&mut self, query: &str) -> bool {
        let Some(matcher) = NameFilter::new(query) else {
            return self.clear_filter();
        };
        let before = self.selected_name().map(str::to_owned);
        match &mut self.filter {
            Some(f) if matcher.narrows(&f.matcher) => {
                self.entries.retain(|e| matcher.matches(&e.name));
                f.matcher = matcher;
            }
            Some(f) => {
                self.entries = matching(&f.all, &matcher);
                f.matcher = matcher;
            }
            None => {
                let all = std::mem::take(&mut self.entries);
                self.entries = matching(&all, &matcher);
                self.filter = Some(ColumnFilter { matcher, all });
            }
        }
        self.reselect(before)
    }

    /// Shows every entry again. Returns true if the selection changed.
    fn clear_filter(&mut self) -> bool {
        let Some(f) = self.filter.take() else {
            return false;
        };
        let before = self.selected_name().map(str::to_owned);
        self.entries = f.all;
        self.reselect(before)
    }

    /// Selects `name` again after the rows changed, else the first row.
    fn reselect(&mut self, name: Option<String>) -> bool {
        let found = name.as_deref().and_then(|n| self.position_of(n));
        self.selected = found.or((!self.entries.is_empty()).then_some(0));
        self.scroll_to_selected = true;
        self.selected_name() != name.as_deref()
    }

    /// Applies a listing message. Returns true if the selected entry changed.
    fn apply(&mut self, msg: ListingMsg) -> bool {
        let before = self.selected_name().map(str::to_owned);
        // A filtered column keeps every entry aside and shows the matches.
        let msg = match (msg, &mut self.filter) {
            (ListingMsg::Chunk(chunk), Some(f)) if !self.reloading => {
                f.all.extend_from_slice(&chunk);
                ListingMsg::Chunk(matching(&chunk, &f.matcher))
            }
            (ListingMsg::Done(entries), Some(f)) => {
                let shown = matching(&entries, &f.matcher);
                f.all = entries;
                ListingMsg::Done(shown)
            }
            (msg @ ListingMsg::Failed(_), _) => {
                self.filter = None;
                msg
            }
            (msg, _) => msg,
        };
        match msg {
            ListingMsg::Hidden(n) => {
                self.hidden = n;
                return false;
            }
            ListingMsg::Chunk(_) if self.reloading => return false,
            ListingMsg::Chunk(chunk) => {
                let start = self.entries.len();
                self.entries.extend(chunk);
                self.status = ColumnStatus::Streaming;
                let found = self.want.as_deref().and_then(|want| {
                    self.entries[start..]
                        .iter()
                        .position(|e| e.name == want)
                        .map(|i| start + i)
                });
                if let Some(i) = found {
                    self.selected = Some(i);
                    self.scroll_to_selected = true;
                } else if self.selected.is_none() && !self.entries.is_empty() {
                    self.selected = Some(0);
                }
            }
            ListingMsg::Done(entries) => {
                self.entries = entries;
                self.status = ColumnStatus::Ready;
                self.job = None;
                let keep = self
                    .want
                    .take()
                    .or_else(|| before.clone().filter(|_| self.user_moved));
                let found = keep.and_then(|name| self.position_of(&name));
                let fallback = self
                    .fallback
                    .take()
                    .filter(|_| !self.entries.is_empty())
                    .map(|i| i.min(self.entries.len() - 1));
                self.selected = found
                    .or(fallback)
                    .or((!self.entries.is_empty()).then_some(0));
                self.scroll_to_selected = !self.reloading;
                self.reloading = false;
            }
            ListingMsg::Failed(err) => {
                self.entries.clear();
                self.selected = None;
                self.status = ColumnStatus::Failed(err);
                self.job = None;
            }
        }
        self.selected_name() != before.as_deref()
    }

    /// Lists the folder again in place, keeping the selection (by name, or
    /// `select` if given) and showing the old rows until the new ones arrive.
    fn reload(&mut self, workers: &mut Workers, select: Option<String>) {
        let Some(dir) = self.dir.clone() else { return };
        // A reload on top of an unfinished one keeps the name it was asked
        // to select (e.g. a pasted copy), or that request would be lost.
        let pending = self.want.take().filter(|_| self.job.is_some());
        self.want = select
            .or(pending)
            .or_else(|| self.selected_name().map(str::to_owned));
        self.fallback = self
            .fallback
            .filter(|_| self.job.is_some())
            .or(self.selected);
        self.user_moved = true;
        self.reloading = !self.entries.is_empty() || self.filter.is_some();
        if !self.reloading {
            self.status = ColumnStatus::Loading;
        }
        self.job = Some(workers.list(dir, self.want.clone()));
    }

    /// Moves the selection by `delta` rows, clamped. Returns true if it moved.
    fn move_by(&mut self, delta: isize) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        let last = self.entries.len() - 1;
        let from = self.selected.unwrap_or(0);
        let to = from.saturating_add_signed(delta).min(last);
        self.select(to)
    }

    fn select(&mut self, index: usize) -> bool {
        if index >= self.entries.len() {
            return false;
        }
        self.user_moved = true;
        self.want = None;
        self.scroll_to_selected = true;
        let changed = self.selected != Some(index);
        self.selected = Some(index);
        changed
    }

    /// Selects `name` now if present, otherwise once the listing delivers it.
    fn select_name(&mut self, name: String) {
        match self.position_of(&name) {
            Some(i) => {
                self.select(i);
            }
            None => self.want = Some(name),
        }
    }
}

/// Preview of the selected file.
pub struct FilePreview {
    pub path: PathBuf,
    pub entry: Entry,
    /// `None` while loading.
    pub content: Option<Arc<Preview>>,
    /// Image previews get a texture the first time they are drawn.
    pub texture: Option<egui::TextureHandle>,
    job: Option<JobHandle>,
    /// Different for every opening, so a preview always opens scrolled to
    /// the top (the view keys its scroll position on it).
    pub opened: u64,
}

impl FilePreview {
    fn key(&self) -> Key {
        Key {
            path: self.path.clone(),
            size: self.entry.size,
            modified: self.entry.modified,
        }
    }
}

/// A new number for each preview opened.
fn next_opening() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Which column a click landed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnRole {
    Parent,
    Current,
    Child,
}

impl ColumnRole {
    pub const ALL: [ColumnRole; 3] = [ColumnRole::Parent, ColumnRole::Current, ColumnRole::Child];
}

/// A row drawn in the last frame (for hint labels).
#[derive(Clone, Copy, Debug)]
pub struct VisibleRow {
    pub role: ColumnRole,
    pub index: usize,
    pub rect: egui::Rect,
    pub is_dir: bool,
}

/// Files being dragged with the mouse.
#[derive(Clone, Debug)]
pub struct Drag {
    pub paths: Vec<PathBuf>,
    /// Folder the drag would drop into right now (for highlighting).
    pub hover_dir: Option<PathBuf>,
}

/// A finished drag: move (or copy, with Ctrl held) `paths` into `dest`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DropRequest {
    pub paths: Vec<PathBuf>,
    pub dest: PathBuf,
    pub copy: bool,
}

pub struct Explorer {
    pub parent: Column,
    pub current: Column,
    pub child: Column,
    /// Set while a file is selected.
    pub preview: Option<FilePreview>,
    preview_cache: PreviewCache,
    /// Rows visible in the current column, for PageUp/PageDown.
    pub page_rows: usize,
    /// Rows drawn in the last frame, written by the view.
    pub visible: Vec<VisibleRow>,
    pub show_preview: bool,
    /// Mouse drag in progress.
    pub drag: Option<Drag>,
    /// Drop waiting for the app to turn into file operations.
    pub drop: Option<DropRequest>,
    /// Files the user opened (Enter, `l`, double-click): the app hands them
    /// to their default apps.
    open_files: Vec<PathBuf>,
    /// VISUAL mode: the row where the range started.
    visual_anchor: Option<usize>,
    /// Items picked with Ctrl+click, Ctrl+A or a selection box, by name,
    /// with the folder they were picked in (they lapse when it changes).
    picked: Option<(PathBuf, HashSet<String>)>,
    /// Where a selection box drag started (screen position).
    pub box_start: Option<egui::Pos2>,
    /// Bumped whenever the picks change (keys the summary cache).
    picks_version: u64,
    /// Last [`Self::chosen_summary`] for picks: (key, count, bytes).
    summary_cache: std::cell::Cell<Option<(SummaryKey, usize, u64)>>,
    pub(crate) workers: Workers,
    /// Git status of the repository the current folder is in.
    pub git: Option<Arc<RepoStatus>>,
    /// Tags to draw as dots on rows (shared with the app).
    pub tags: Arc<ferrite_core::tags::Tags>,
    git_job: Option<JobHandle>,
    /// The folder git status was last asked for.
    git_for: Option<PathBuf>,
    /// Sizes of the current folder's children (from the index).
    pub sizes: Option<Arc<DirSizes>>,
    /// Draw size bars behind rows.
    pub size_bars: bool,
    /// Differences from the other pane (Compare panes), for this folder.
    pub diffs: Option<(
        PathBuf,
        Arc<std::collections::HashMap<String, ferrite_core::compare::Diff>>,
    )>,
    /// Preferred column widths (dragged by the user).
    pub widths: view::ColumnWidths,
    /// The widths changed and should be saved.
    pub widths_changed: bool,
    /// Show file names without their extension.
    pub hide_extensions: bool,
    /// Detail columns (size, %, items, modified) in the current column.
    pub details: bool,
    /// A right-click asked for a menu here: on the selected items (`true`)
    /// or on the folder's empty space.
    pub menu_request: Option<(egui::Pos2, bool)>,
    /// Columns, details list or grid.
    pub view: ViewMode,
    /// Grouping in the list and grid views.
    pub group: GroupBy,
    /// Group headers of the current folder (list and grid views).
    pub groups: Option<Groups>,
    /// A list header was clicked: sort by this key.
    pub header_sort: Option<SortKey>,
    /// Cells per row in the grid view (written by the view).
    pub grid_cols: usize,
    /// Thumbnails for the grid view.
    pub thumbs: crate::thumbs::Thumbs,
    /// Folders visited, for back and forward.
    history: History,
    /// What was selected in the current folder as of the last poll (the
    /// selection to restore when coming back to it).
    last_selected: Option<String>,
}

impl Explorer {
    pub fn new(mut workers: Workers, start: PathBuf) -> Self {
        let (parent, current) = Self::columns_for(&mut workers, start, None);
        let thumbs = crate::thumbs::Thumbs::new(workers.waker());
        Self {
            parent,
            current,
            child: Column::default(),
            preview: None,
            preview_cache: PreviewCache::default(),
            page_rows: 10,
            visible: Vec::new(),
            show_preview: true,
            drag: None,
            drop: None,
            open_files: Vec::new(),
            visual_anchor: None,
            picked: None,
            box_start: None,
            picks_version: 0,
            summary_cache: std::cell::Cell::new(None),
            workers,
            git: None,
            tags: Arc::default(),
            git_job: None,
            git_for: None,
            sizes: None,
            size_bars: true,
            diffs: None,
            widths: view::ColumnWidths::default(),
            widths_changed: false,
            history: History::default(),
            last_selected: None,
            hide_extensions: false,
            details: false,
            menu_request: None,
            view: ViewMode::Columns,
            group: GroupBy::None,
            groups: None,
            header_sort: None,
            grid_cols: 1,
            thumbs,
        }
    }

    fn columns_for(
        workers: &mut Workers,
        dir: PathBuf,
        select: Option<String>,
    ) -> (Column, Column) {
        let parent = match parent_of(&dir) {
            Some(up) => Column::load(workers, up, Some(dir_name(&dir))),
            None => Column::default(),
        };
        (parent, Column::load(workers, dir, select))
    }

    /// Drops kept previews, so new preview settings apply to them.
    pub fn forget_previews(&mut self) {
        self.preview_cache = PreviewCache::default();
    }

    /// For components that need their own jobs (e.g. path completion).
    pub fn workers_mut(&mut self) -> &mut Workers {
        &mut self.workers
    }

    /// Applies pending worker events and returns the ones that belong to
    /// someone else. Call once per frame.
    pub fn poll(&mut self) -> Vec<Event> {
        let mut foreign = Vec::new();
        while let Some(event) = self.workers.try_recv() {
            if let Some(event) = self.handle(event) {
                foreign.push(event);
            }
        }
        self.sync_git();
        self.note_visit();
        foreign
    }

    /// Records a move to another folder in the back/forward history.
    fn note_visit(&mut self) {
        let Some(dir) = &self.current.dir else { return };
        if self.history.here() != Some(dir) {
            self.history.visit(dir.clone(), self.last_selected.take());
        }
        self.last_selected = self.current.selected_name().map(str::to_owned);
    }

    /// Goes to the previous folder in history. False if there is none.
    pub fn go_back(&mut self) -> bool {
        self.note_visit();
        let selected = self.current.selected_name().map(str::to_owned);
        match self.history.back(selected) {
            Some(visit) => {
                self.navigate_to(visit.dir, visit.selected);
                true
            }
            None => false,
        }
    }

    /// Undoes [`Explorer::go_back`]. False if there is nothing ahead.
    pub fn go_forward(&mut self) -> bool {
        self.note_visit();
        let selected = self.current.selected_name().map(str::to_owned);
        match self.history.forward(selected) {
            Some(visit) => {
                self.navigate_to(visit.dir, visit.selected);
                true
            }
            None => false,
        }
    }

    /// Asks for git status when the current folder moved to a place the
    /// last status does not cover.
    fn sync_git(&mut self) {
        let Some(dir) = self.current.dir.clone() else {
            return;
        };
        if self.git_for.as_ref() == Some(&dir) {
            return;
        }
        let same_repo = self.git.as_ref().is_some_and(|g| g.contains(&dir));
        let pending = self.git_job.is_some();
        self.git_for = Some(dir.clone());
        if !same_repo || pending {
            self.git_job = Some(self.workers.submit(Command::GitStatus(dir)));
        }
    }

    /// Recomputes git status (after file changes).
    pub fn refresh_git(&mut self) {
        if let Some(dir) = self.current.dir.clone() {
            self.git_for = Some(dir.clone());
            self.git_job = Some(self.workers.submit(Command::GitStatus(dir)));
        }
    }

    /// The current folder is on an SFTP server or in a bucket.
    pub fn is_remote(&self) -> bool {
        let dir = self.current.dir.as_deref();
        dir.is_some_and(ferrite_core::remote::is_remote)
    }

    /// The folders this pane shows (to be watched for outside changes).
    pub fn shown_dirs(&self) -> impl Iterator<Item = &PathBuf> {
        [&self.parent, &self.current, &self.child]
            .into_iter()
            .filter_map(|c| c.dir.as_ref())
    }

    /// Lists again, in place, every column showing one of `changed`; the
    /// selection stays on the same name. Returns true if anything reloads.
    pub fn dirs_changed(&mut self, changed: &std::collections::HashSet<PathBuf>) -> bool {
        let mut any = false;
        for column in [&mut self.parent, &mut self.current, &mut self.child] {
            if column.dir.as_ref().is_some_and(|d| changed.contains(d))
                && !matches!(column.status, ColumnStatus::Loading)
            {
                column.reload(&mut self.workers, None);
                any = true;
            }
        }
        any
    }

    /// How this pane sorts its folders.
    pub fn sort(&self) -> SortOrder {
        self.workers.options.sort
    }

    /// What this pane lists, and in which order.
    pub fn list_options(&self) -> ListOptions {
        self.workers.options
    }

    /// Lists every column again with `options` (sort, hidden files).
    pub fn set_list_options(&mut self, options: ListOptions) {
        if self.workers.options == options {
            return;
        }
        self.workers.options = options;
        self.refresh(None);
    }

    /// Sorts every column by `order` (listed again, in place).
    pub fn set_sort(&mut self, order: SortOrder) {
        let options = ListOptions {
            sort: order,
            ..self.workers.options
        };
        self.set_list_options(options);
    }

    /// Sets the current folder's sizes; in size order, its folders are then
    /// placed by their totals (the listing could only sort the files).
    pub fn set_sizes(&mut self, sizes: Arc<DirSizes>) {
        self.sizes = Some(sizes);
        self.sort_by_known_sizes();
        if self.groups.is_some() {
            self.regroup();
        }
    }

    /// Re-sorts the current column by folder totals, keeping the selection.
    fn sort_by_known_sizes(&mut self) {
        /// Above this, re-sorting on the UI thread could cost a frame.
        const MAX_RESORT: usize = 50_000;
        let order = self.workers.options.sort;
        if order.key != SortKey::Size
            || self.current.entries.len() > MAX_RESORT
            || self.current.is_loading()
        {
            return;
        }
        let Some(sizes) = self.current_sizes().cloned() else {
            return;
        };
        let selected = self.current.selected_name().map(str::to_owned);
        let dir_size = |e: &Entry| sizes.get(&e.name);
        sort_entries_by(&mut self.current.entries, order, &dir_size);
        if let Some(i) = selected.and_then(|n| self.current.position_of(&n)) {
            self.current.selected = Some(i);
            self.current.scroll_to_selected = true;
        }
    }

    /// Switches the view and grouping. Leaving a grouping lists the folder
    /// again in plain sort order.
    pub fn set_view(&mut self, view: ViewMode, group: GroupBy) {
        if (view, group) == (self.view, self.group) {
            return;
        }
        let was_grouped = self.groups.is_some();
        self.view = view;
        self.group = group;
        self.current.scroll_to_selected = true;
        if self.grouping() {
            self.regroup();
        } else {
            self.groups = None;
            if was_grouped {
                self.refresh(None);
            }
        }
    }

    /// Whether the current folder is shown grouped.
    fn grouping(&self) -> bool {
        self.view != ViewMode::Columns && self.group != GroupBy::None
    }

    /// Orders the current folder by group and builds its headers, keeping
    /// the selection.
    fn regroup(&mut self) {
        /// Above this, re-sorting on the UI thread could cost a frame.
        const MAX_REGROUP: usize = 50_000;
        if !self.grouping() || self.current.is_loading() || self.current.entries.len() > MAX_REGROUP
        {
            self.groups = None;
            return;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let today = ferrite_core::time::local_day_start(now);
        let selected = self.current.selected_name().map(str::to_owned);
        grouping::sort_grouped(&mut self.current.entries, self.group, today);
        let mut groups = Groups::build(&self.current.entries, self.group, today);
        groups.dir = self.current.dir.clone();
        self.groups = Some(groups);
        if let Some(i) = selected.and_then(|n| self.current.position_of(&n)) {
            self.current.selected = Some(i);
            self.current.scroll_to_selected = true;
        }
    }

    /// Headers for the current folder, if they still match its entries.
    pub fn current_groups(&self) -> Option<&Groups> {
        self.groups
            .as_ref()
            .filter(|g| g.dir == self.current.dir && g.entries == self.current.entries.len())
    }

    /// Size data for the current folder, if it is for that folder.
    pub fn current_sizes(&self) -> Option<&DirSizes> {
        self.sizes
            .as_deref()
            .filter(|s| self.current.dir.as_deref() == Some(s.dir.as_path()))
    }

    /// Applies an event if one of our jobs sent it; otherwise hands it back.
    fn handle(&mut self, event: Event) -> Option<Event> {
        match event {
            Event::Listing { job, msg } => {
                if self.current.job_id() == Some(job) {
                    // A reload can change the selected file itself (edited
                    // elsewhere): its preview must follow.
                    let done = matches!(msg, ListingMsg::Done(_));
                    if self.current.apply(msg) || self.preview_is_stale() {
                        self.clamp_visual();
                        self.selection_changed();
                    }
                    if done {
                        self.sort_by_known_sizes();
                        self.regroup();
                    }
                } else if self.parent.job_id() == Some(job) {
                    self.parent.apply(msg);
                } else if self.child.job_id() == Some(job) {
                    self.child.apply(msg);
                } else {
                    return Some(Event::Listing { job, msg });
                }
            }
            Event::Preview { job, preview } => match &mut self.preview {
                Some(p) if p.job.as_ref().map(JobHandle::id) == Some(job) => {
                    p.content = Some(Arc::new(preview));
                    p.job = None;
                }
                _ => return Some(Event::Preview { job, preview }),
            },
            Event::Git { job, status } => {
                if self.git_job.as_ref().map(JobHandle::id) != Some(job) {
                    return Some(Event::Git { job, status });
                }
                self.git_job = None;
                self.git = status;
            }
            other => return Some(other),
        }
        None
    }

    /// Runs a navigation action; other actions are ignored here.
    pub fn perform(&mut self, action: Action) {
        let (step, page) = if self.view == ViewMode::Grid {
            let cols = self.grid_cols.max(1);
            (cols as isize, (cols * self.page_rows.max(1)) as isize)
        } else {
            (1, self.page_rows.max(1) as isize)
        };
        let moved = match action {
            Action::MoveDown => self.current.move_by(step),
            Action::MoveUp => self.current.move_by(-step),
            Action::MoveLeft => self.current.move_by(-1),
            Action::MoveRight => self.current.move_by(1),
            Action::PageDown => self.current.move_by(page),
            Action::PageUp => self.current.move_by(-page),
            Action::First => self.current.move_by(isize::MIN),
            Action::Last => self.current.move_by(isize::MAX),
            Action::Parent => {
                self.go_up();
                false
            }
            Action::Open => {
                self.open();
                false
            }
            Action::ToggleVisual => {
                self.toggle_visual();
                false
            }
            Action::TogglePreview => {
                self.show_preview = !self.show_preview;
                false
            }
            _ => false,
        };
        if moved {
            self.selection_changed();
        }
    }

    // -- Mouse selection -----------------------------------------------------

    /// Names picked in the current folder, if any.
    pub fn picked(&self) -> Option<&HashSet<String>> {
        match &self.picked {
            Some((dir, names)) if self.current.dir.as_ref() == Some(dir) && !names.is_empty() => {
                Some(names)
            }
            _ => None,
        }
    }

    /// Whether row `index` of the current column is part of the selection
    /// (the VISUAL range or the picked items).
    pub fn is_chosen(&self, index: usize) -> bool {
        self.visual_range().is_some_and(|r| r.contains(&index))
            || self.picked().is_some_and(|p| {
                self.current
                    .entries
                    .get(index)
                    .is_some_and(|e| p.contains(&e.name))
            })
    }

    /// Picks exactly `names` in the current folder.
    fn set_picked(&mut self, names: HashSet<String>) {
        self.visual_anchor = None;
        self.picks_version += 1;
        self.picked = self.current.dir.clone().map(|dir| (dir, names));
    }

    /// The selection as names: picked items, the VISUAL range, else the
    /// selected row.
    fn chosen_names(&self) -> HashSet<String> {
        let names = self.targets_where(|_| true).into_iter();
        names
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect()
    }

    /// A click with modifiers: Ctrl toggles the item, Shift selects the
    /// range from the selected row, a plain click selects just it.
    pub fn click_with(&mut self, role: ColumnRole, index: usize, mods: egui::Modifiers) {
        if role != ColumnRole::Current || !(mods.command || mods.shift) {
            self.select_none();
            self.click(role, index);
            return;
        }
        if mods.shift {
            let anchor = self
                .visual_anchor
                .or(self.current.selected)
                .unwrap_or(index);
            self.picked = None;
            if self.current.select(index) {
                self.selection_changed();
            }
            self.visual_anchor = Some(anchor);
            return;
        }
        let Some(name) = self.current.entries.get(index).map(|e| e.name.clone()) else {
            return;
        };
        let mut names = match self.picked() {
            Some(p) => p.clone(),
            None => self.chosen_names(),
        };
        if !names.remove(&name) {
            names.insert(name);
        }
        self.set_picked(names);
        if self.current.select(index) {
            self.selection_changed();
        }
    }

    /// Picks every item in the current folder.
    pub fn select_all(&mut self) {
        let names = self
            .current
            .entries
            .iter()
            .map(|e| e.name.clone())
            .collect();
        self.set_picked(names);
    }

    /// Drops picked items and the VISUAL range.
    pub fn select_none(&mut self) {
        self.visual_anchor = None;
        self.picked = None;
        self.picks_version += 1;
    }

    /// Picks what is not selected and unpicks what is.
    pub fn invert_selection(&mut self) {
        let chosen = self.chosen_names();
        let names = self
            .current
            .entries
            .iter()
            .filter(|e| !chosen.contains(&e.name))
            .map(|e| e.name.clone())
            .collect();
        self.set_picked(names);
    }

    /// Picks the current column's rows whose rects meet `area` (a
    /// selection box), adding to the picks when `add` is set.
    pub fn pick_in_box(&mut self, area: egui::Rect, add: bool) {
        let rows: Vec<String> = self
            .visible
            .iter()
            .filter(|r| r.role == ColumnRole::Current && r.rect.intersects(area))
            .filter_map(|r| self.current.entries.get(r.index).map(|e| e.name.clone()))
            .collect();
        let mut names = match (add, self.picked()) {
            (true, Some(p)) => p.clone(),
            _ => HashSet::new(),
        };
        names.extend(rows);
        self.set_picked(names);
    }

    /// How many items the selection holds and their total size (folders
    /// count with the size the index knows, if any).
    /// Runs every frame, so a VISUAL range only looks at its rows and picks
    /// are summed once per change.
    pub fn chosen_summary(&self) -> (usize, u64) {
        let sizes = self.current_sizes();
        let size_of = |e: &Entry| {
            if e.is_dir() {
                sizes.and_then(|s| s.get(&e.name)).unwrap_or(0)
            } else {
                e.size
            }
        };
        if let Some(range) = self.visual_range() {
            let rows = range.filter_map(|i| self.current.entries.get(i));
            return rows.fold((0, 0), |(n, b), e| (n + 1, b + size_of(e)));
        }
        let Some(picked) = self.picked() else {
            let selected = self.current.selected_entry();
            return selected.map_or((0, 0), |e| (1, size_of(e)));
        };
        let key = SummaryKey {
            version: self.picks_version,
            entries: self.current.entries.len(),
            sizes: sizes.map(|s| s as *const DirSizes as usize),
        };
        if let Some((k, n, b)) = self.summary_cache.get()
            && k == key
        {
            return (n, b);
        }
        let rows = self
            .current
            .entries
            .iter()
            .filter(|e| picked.contains(&e.name));
        let (n, b) = rows.fold((0, 0), |(n, b), e| (n + 1, b + size_of(e)));
        self.summary_cache.set(Some((key, n, b)));
        (n, b)
    }

    // -- VISUAL mode ---------------------------------------------------------

    pub fn is_visual(&self) -> bool {
        self.visual_anchor.is_some()
    }

    pub fn toggle_visual(&mut self) {
        self.visual_anchor = match self.visual_anchor {
            Some(_) => None,
            None => self.current.selected,
        };
    }

    pub fn exit_visual(&mut self) {
        self.visual_anchor = None;
    }

    fn clamp_visual(&mut self) {
        if self
            .visual_anchor
            .is_some_and(|a| a >= self.current.entries.len())
        {
            self.visual_anchor = None;
        }
    }

    /// Rows in the VISUAL range (inclusive), if VISUAL mode is on.
    pub fn visual_range(&self) -> Option<std::ops::RangeInclusive<usize>> {
        let anchor = self.visual_anchor?;
        let cursor = self.current.selected?;
        Some(anchor.min(cursor)..=anchor.max(cursor))
    }

    /// Paths the next operation applies to: the VISUAL range, else the
    /// selected entry.
    pub fn targets(&self) -> Vec<PathBuf> {
        self.targets_where(|_| true)
    }

    /// The files (not folders) among [`Self::targets`].
    pub fn target_files(&self) -> Vec<PathBuf> {
        self.targets_where(|e| !e.is_dir())
    }

    fn targets_where(&self, keep: impl Fn(&Entry) -> bool) -> Vec<PathBuf> {
        let Some(dir) = &self.current.dir else {
            return Vec::new();
        };
        if self.visual_range().is_none()
            && let Some(picked) = self.picked()
        {
            return self
                .current
                .entries
                .iter()
                .filter(|e| picked.contains(&e.name) && keep(e))
                .map(|e| dir.join(&e.name))
                .collect();
        }
        let range = match (self.visual_range(), self.current.selected) {
            (Some(r), _) => r,
            (None, Some(i)) => i..=i,
            (None, None) => return Vec::new(),
        };
        range
            .filter_map(|i| self.current.entries.get(i))
            .filter(|e| keep(e))
            .map(|e| dir.join(&e.name))
            .collect()
    }

    /// Re-lists all three columns in place (after file operations), keeping
    /// selections; `select` picks a new name in the current folder.
    pub fn refresh(&mut self, select: Option<String>) {
        self.parent.reload(&mut self.workers, None);
        self.current.reload(&mut self.workers, select);
        self.child.reload(&mut self.workers, None);
        self.refresh_git();
    }

    /// Filters the current folder to names matching `query` (blank shows
    /// everything).
    pub fn set_filter(&mut self, query: &str) {
        self.visual_anchor = None;
        if self.current.set_filter(query) {
            self.selection_changed();
        }
    }

    /// Shows the whole current folder again. Returns false if it was not
    /// filtered.
    pub fn clear_filter(&mut self) -> bool {
        if self.current.filter.is_none() {
            return false;
        }
        self.visual_anchor = None;
        if self.current.clear_filter() {
            self.selection_changed();
        }
        self.sort_by_known_sizes();
        true
    }

    /// Files opened since the last call, for the app to launch.
    pub fn take_open_files(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut self.open_files)
    }

    /// The drop the view recorded, if any.
    pub fn take_drop(&mut self) -> Option<DropRequest> {
        self.drop.take()
    }

    /// Paths a drag starting on `role`/`index` carries: the VISUAL range if
    /// the row is in it, else just that row.
    pub fn drag_paths(&self, role: ColumnRole, index: usize) -> Vec<PathBuf> {
        let column = match role {
            ColumnRole::Parent => &self.parent,
            ColumnRole::Current => &self.current,
            ColumnRole::Child => &self.child,
        };
        let in_range = role == ColumnRole::Current && self.is_chosen(index);
        if in_range {
            return self.targets();
        }
        match (&column.dir, column.entries.get(index)) {
            (Some(dir), Some(e)) => vec![dir.join(&e.name)],
            _ => Vec::new(),
        }
    }

    // -- Jumping -------------------------------------------------------------

    /// Shows `dir` as the current folder, selecting `select` once listed.
    pub fn navigate_to(&mut self, dir: PathBuf, select: Option<String>) {
        self.visual_anchor = None;
        let here = self.current.dir.as_deref() == Some(dir.as_path());
        let shown = |name: &String| self.current.position_of(name).is_some();
        if !here || select.as_ref().is_some_and(|n| !shown(n)) {
            self.current.clear_filter();
        }
        if here {
            if let Some(name) = select {
                self.current.select_name(name);
                self.selection_changed();
            }
            return;
        }
        let (parent, current) = Self::columns_for(&mut self.workers, dir, select);
        self.parent = parent;
        self.current = current;
        self.child = Column::default();
        self.stash_preview();
    }

    /// Shows `path`'s folder with `path` selected (for files and folders).
    pub fn reveal(&mut self, path: &Path) {
        match parent_of(path) {
            Some(dir) => self.navigate_to(dir, Some(dir_name(path))),
            None => self.navigate_to(path.to_path_buf(), None),
        }
    }

    /// Mouse: single click selects; clicks in the side columns navigate there.
    pub fn click(&mut self, role: ColumnRole, index: usize) {
        match role {
            ColumnRole::Current => {}
            ColumnRole::Parent => {
                if !self.go_up() {
                    return;
                }
            }
            ColumnRole::Child => {
                if !self.open() {
                    return;
                }
            }
        }
        if self.current.select(index) {
            self.selection_changed();
        }
    }

    /// Moves to the parent folder. Returns false at the top.
    pub fn go_up(&mut self) -> bool {
        self.visual_anchor = None;
        let Some(here) = self.current.dir.clone() else {
            return false;
        };
        let Some(up) = parent_of(&here) else {
            return false;
        };
        self.current.clear_filter();
        self.child = std::mem::take(&mut self.current);
        self.current = std::mem::take(&mut self.parent);
        if self.current.dir.as_deref() != Some(up.as_path()) {
            self.current = Column::load(&mut self.workers, up.clone(), None);
        }
        self.current.select_name(dir_name(&here));
        self.parent = match parent_of(&up) {
            Some(grand) => Column::load(&mut self.workers, grand, Some(dir_name(&up))),
            None => Column::default(),
        };
        self.selection_changed();
        true
    }

    /// Opens the selected folder. Returns false if a file (or nothing) is selected.
    /// Opens the selected folder. On a file, or in a VISUAL range holding
    /// files, asks the app to open the files with their default apps.
    pub fn open(&mut self) -> bool {
        let Some(entry) = self.current.selected_entry() else {
            self.visual_anchor = None;
            return false;
        };
        // Files open in their apps: the selected one, or every file in the
        // VISUAL range (even with the cursor on a folder).
        let files = self.target_files();
        // Archives open as read-only folders.
        let archive = !entry.is_dir()
            && !self.is_visual()
            && !self.is_remote()
            && ferrite_core::archive::format_of(&entry.name).is_some();
        if !entry.is_dir() && !archive || (self.is_visual() && !files.is_empty()) {
            self.open_files = files;
            self.visual_anchor = None;
            return false;
        }
        self.visual_anchor = None;
        let Some(target) = self.current.selected_path() else {
            return false;
        };
        self.current.clear_filter();
        let child = std::mem::take(&mut self.child);
        self.parent = std::mem::take(&mut self.current);
        self.current = if child.dir.as_deref() == Some(target.as_path()) {
            child
        } else {
            Column::load(&mut self.workers, target, None)
        };
        self.current.scroll_to_selected = true;
        self.selection_changed();
        true
    }

    /// Loads whatever the new selection needs: a child listing for folders,
    /// a text preview for files. Old jobs are cancelled by dropping them.
    fn selection_changed(&mut self) {
        let (Some(entry), Some(path)) = (
            self.current.selected_entry().cloned(),
            self.current.selected_path(),
        ) else {
            self.child = Column::default();
            self.stash_preview();
            return;
        };
        if entry.is_dir() {
            self.stash_preview();
            if self.child.dir.as_deref() != Some(path.as_path()) {
                self.child = Column::load(&mut self.workers, path, None);
            }
        } else {
            self.child = Column::default();
            let same = self.preview.as_ref().is_some_and(|p| {
                p.path == path && p.entry.size == entry.size && p.entry.modified == entry.modified
            });
            if !same {
                self.stash_preview();
                let mut preview = FilePreview {
                    path,
                    entry,
                    content: None,
                    texture: None,
                    job: None,
                    opened: next_opening(),
                };
                match self.preview_cache.take(&preview.key()) {
                    Some(hit) => {
                        preview.content = Some(hit.preview);
                        preview.texture = hit.texture;
                    }
                    None => {
                        preview.job =
                            Some(self.workers.submit(Command::Preview(preview.path.clone())));
                    }
                }
                self.preview = Some(preview);
            }
        }
    }

    /// The preview shows an older version of the selected file.
    fn preview_is_stale(&self) -> bool {
        match (&self.preview, self.current.selected_entry()) {
            (Some(p), Some(e)) => {
                p.path.file_name() == Some(std::ffi::OsStr::new(&e.name))
                    && (p.entry.size != e.size || p.entry.modified != e.modified)
            }
            _ => false,
        }
    }

    /// Moves the current preview (if loaded) into the cache.
    fn stash_preview(&mut self) {
        if let Some(old) = self.preview.take()
            && let Some(content) = old.content.clone()
        {
            self.preview_cache.put(
                old.key(),
                Cached {
                    preview: content,
                    texture: old.texture,
                },
            );
        }
    }

    /// True while any listing (including an in-place reload) or preview runs.
    pub fn is_busy(&self) -> bool {
        self.parent.job.is_some()
            || self.current.job.is_some()
            || self.child.job.is_some()
            || self.preview.as_ref().is_some_and(|p| p.content.is_none())
    }

    /// Blocks until all jobs finish. For tests only; never call from the UI.
    #[cfg(test)]
    pub(crate) fn settle(&mut self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while self.is_busy() {
            assert!(std::time::Instant::now() < deadline, "jobs did not finish");
            if let Some(event) = self
                .workers
                .recv_timeout(std::time::Duration::from_millis(50))
            {
                self.handle(event);
            }
        }
    }
}

/// Last path component, or the whole path for roots like `C:\`.
fn dir_name(path: &Path) -> String {
    if let Some(server) = ferrite_core::shares::share_parent(path) {
        // `\\server\share`: listed as `share` in `\\server`.
        let text = path.to_string_lossy();
        let share = text[server.as_os_str().len()..].trim_matches('\\');
        return share.to_owned();
    }
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// The folder above `path`; a share's top folder goes up to its server.
fn parent_of(path: &Path) -> Option<PathBuf> {
    if ferrite_core::remote::is_root(path) {
        return None;
    }
    path.parent()
        .map(Path::to_path_buf)
        .or_else(|| ferrite_core::shares::share_parent(path))
}

/// Scroll offset that brings row `index` into a viewport, or `None` if it is
/// already fully visible.
pub fn scroll_into_view(index: usize, row_height: f32, offset: f32, viewport: f32) -> Option<f32> {
    let top = index as f32 * row_height;
    let bottom = top + row_height;
    if top < offset {
        Some(top)
    } else if bottom > offset + viewport {
        Some((bottom - viewport).max(0.0))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// tmp/
    ///   alpha/  (inner/, notes.txt)
    ///   beta/
    ///   readme.md
    fn tree() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let alpha = tmp.path().join("alpha");
        fs::create_dir_all(alpha.join("inner")).unwrap();
        fs::write(alpha.join("notes.txt"), "first line\nsecond line\n").unwrap();
        fs::create_dir(tmp.path().join("beta")).unwrap();
        fs::write(tmp.path().join("readme.md"), "# Hello\n").unwrap();
        tmp
    }

    fn explorer_at(path: &Path) -> Explorer {
        let mut ex = Explorer::new(Workers::new(|| {}), path.to_path_buf());
        ex.settle();
        ex
    }

    fn names(col: &Column) -> Vec<&str> {
        col.entries.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn starts_with_parent_current_and_child() {
        let tmp = tree();
        let ex = explorer_at(&tmp.path().join("alpha"));
        assert_eq!(names(&ex.current), ["inner", "notes.txt"]);
        assert_eq!(ex.parent.selected_entry().unwrap().name, "alpha");
        // First row (a folder) is selected, so its listing is the child.
        assert_eq!(ex.current.selected, Some(0));
        assert_eq!(ex.child.dir, Some(tmp.path().join("alpha").join("inner")));
        assert!(ex.preview.is_none());
    }

    #[test]
    fn selecting_a_file_loads_its_preview() {
        let tmp = tree();
        let mut ex = explorer_at(&tmp.path().join("alpha"));
        ex.perform(Action::MoveDown);
        ex.settle();
        assert_eq!(ex.child.dir, None);
        let preview = ex.preview.as_ref().unwrap();
        assert_eq!(preview.entry.name, "notes.txt");
        let Some(Preview::Text { lines, .. }) = preview.content.as_deref() else {
            panic!("expected text, got {:?}", preview.content);
        };
        assert_eq!(lines, &["first line", "second line"]);
    }

    #[test]
    fn preview_follows_a_file_edited_elsewhere() {
        let tmp = tree();
        let alpha = tmp.path().join("alpha");
        let mut ex = explorer_at(&alpha);
        ex.perform(Action::MoveDown);
        ex.settle();
        fs::write(
            alpha.join("notes.txt"),
            "changed elsewhere, and longer
",
        )
        .unwrap();
        assert!(ex.dirs_changed(&[alpha.clone()].into()));
        ex.settle();
        let preview = ex.preview.as_ref().unwrap();
        assert_eq!(preview.entry.name, "notes.txt");
        let Some(Preview::Text { lines, .. }) = preview.content.as_deref() else {
            panic!("expected text, got {:?}", preview.content);
        };
        assert_eq!(lines, &["changed elsewhere, and longer"]);
    }

    #[test]
    fn a_reopened_preview_starts_at_the_top() {
        let tmp = tree();
        let mut ex = explorer_at(&tmp.path().join("alpha"));
        ex.perform(Action::MoveDown);
        ex.settle();
        let first = ex.preview.as_ref().unwrap().opened;
        ex.perform(Action::MoveUp);
        ex.perform(Action::MoveDown);
        ex.settle();
        // Same file, but a new opening: its scroll position starts fresh.
        assert_ne!(ex.preview.as_ref().unwrap().opened, first);
    }

    #[test]
    fn revisiting_a_file_uses_the_cached_preview() {
        let tmp = tree();
        let mut ex = explorer_at(&tmp.path().join("alpha"));
        ex.perform(Action::MoveDown); // notes.txt
        ex.settle();
        let first = ex.preview.as_ref().unwrap().content.clone().unwrap();
        ex.perform(Action::MoveUp); // inner (a folder)
        ex.settle();
        assert!(ex.preview.is_none());
        ex.perform(Action::MoveDown);
        let again = ex.preview.as_ref().unwrap();
        assert!(again.job.is_none(), "served from the cache");
        assert!(Arc::ptr_eq(again.content.as_ref().unwrap(), &first));
    }

    /// Draws every kind of preview headlessly to catch layout panics.
    #[test]
    fn renders_every_preview_kind() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::write(dir.join("a.rs"), "fn main() {\n    println!(\"hi\");\n}\n").unwrap();
        fs::write(
            dir.join("b.md"),
            "# T\n\n- [x] item\n\n> q\n\n```\ncode\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n",
        )
        .unwrap();
        image_png(&dir.join("c.png"));
        let mut zip = zip::ZipWriter::new(fs::File::create(dir.join("d.zip")).unwrap());
        zip.start_file("x/y.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.finish().unwrap();
        fs::write(dir.join("e.pdf"), "%PDF").unwrap();
        let mut ex = explorer_at(dir);
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1240.0, 700.0),
            )),
            ..Default::default()
        };
        for i in 0..5 {
            ex.current.select(i);
            ex.selection_changed();
            ex.settle();
            assert!(ex.preview.as_ref().unwrap().content.is_some());
            for _ in 0..2 {
                let _ = ctx.run_ui(input.clone(), |ui| {
                    view::show(ui, &mut ex, &[]);
                });
            }
        }
        // The image got a texture, which the cache keeps.
        ex.current.select(2);
        ex.selection_changed();
        ex.current.select(0);
        ex.selection_changed();
        ex.current.select(2);
        ex.selection_changed();
        assert!(ex.preview.as_ref().unwrap().texture.is_some());
    }

    fn image_png(path: &Path) {
        image::RgbaImage::from_pixel(40, 30, image::Rgba([232, 116, 59, 255]))
            .save(path)
            .unwrap();
    }

    #[test]
    fn going_up_reselects_the_folder_we_came_from() {
        let tmp = tree();
        let mut ex = explorer_at(&tmp.path().join("alpha"));
        assert!(ex.go_up());
        ex.settle();
        assert_eq!(ex.current.dir.as_deref(), Some(tmp.path()));
        assert_eq!(ex.current.selected_entry().unwrap().name, "alpha");
        assert_eq!(names(&ex.child), ["inner", "notes.txt"]);
        assert_eq!(
            ex.parent.selected_entry().unwrap().name,
            dir_name(tmp.path())
        );
    }

    #[test]
    fn opening_reuses_the_child_listing() {
        let tmp = tree();
        let mut ex = explorer_at(tmp.path());
        assert_eq!(ex.current.selected_entry().unwrap().name, "alpha");
        assert!(ex.open());
        // No settle needed: the child listing becomes the current one as-is.
        assert_eq!(names(&ex.current), ["inner", "notes.txt"]);
        assert_eq!(ex.parent.selected_entry().unwrap().name, "alpha");
        ex.settle();
        assert_eq!(ex.child.dir, Some(tmp.path().join("alpha").join("inner")));
    }

    #[test]
    fn open_on_a_file_does_nothing() {
        let tmp = tree();
        let mut ex = explorer_at(tmp.path());
        ex.perform(Action::Last);
        ex.settle();
        assert_eq!(ex.current.selected_entry().unwrap().name, "readme.md");
        assert!(!ex.open());
        assert_eq!(ex.current.dir.as_deref(), Some(tmp.path()));
    }

    #[test]
    fn movement_is_clamped() {
        let tmp = tree();
        let mut ex = explorer_at(tmp.path());
        ex.perform(Action::MoveUp);
        assert_eq!(ex.current.selected, Some(0));
        ex.perform(Action::PageDown);
        assert_eq!(ex.current.selected, Some(2));
        ex.perform(Action::First);
        assert_eq!(ex.current.selected, Some(0));
    }

    #[test]
    fn clicking_the_child_column_opens_and_selects() {
        let tmp = tree();
        let mut ex = explorer_at(tmp.path());
        ex.click(ColumnRole::Child, 1);
        ex.settle();
        assert_eq!(ex.current.dir, Some(tmp.path().join("alpha")));
        assert_eq!(ex.current.selected_entry().unwrap().name, "notes.txt");
        assert!(ex.preview.is_some());

        ex.click(ColumnRole::Parent, 1);
        ex.settle();
        assert_eq!(ex.current.dir.as_deref(), Some(tmp.path()));
        assert_eq!(ex.current.selected_entry().unwrap().name, "beta");
    }

    #[test]
    fn unreadable_folder_reports_failure() {
        let tmp = tree();
        let mut ex = explorer_at(tmp.path());
        let gone = tmp.path().join("alpha");
        fs::remove_dir_all(&gone).unwrap();
        // Selection is still on "alpha"; re-open it to trigger a fresh listing.
        ex.child = Column::default();
        assert!(ex.open());
        ex.settle();
        assert!(matches!(ex.current.status, ColumnStatus::Failed(_)));
        assert!(ex.current.entries.is_empty());
    }

    #[test]
    fn stale_results_are_ignored() {
        let tmp = tree();
        let mut ex = explorer_at(tmp.path());
        // Answer for a job nobody owns any more: handed back, not applied.
        let returned = ex.handle(Event::Listing {
            job: 9_999,
            msg: ListingMsg::Done(Vec::new()),
        });
        assert!(returned.is_some());
        assert_eq!(names(&ex.current), ["alpha", "beta", "readme.md"]);
    }

    #[test]
    fn scroll_into_view_math() {
        assert_eq!(scroll_into_view(0, 52.0, 0.0, 520.0), None);
        assert_eq!(scroll_into_view(9, 52.0, 0.0, 520.0), None);
        assert_eq!(scroll_into_view(10, 52.0, 0.0, 520.0), Some(52.0));
        assert_eq!(scroll_into_view(2, 52.0, 200.0, 520.0), Some(104.0));
    }

    #[test]
    fn visual_mode_selects_a_range() {
        let tmp = tree();
        let mut ex = explorer_at(tmp.path());
        assert_eq!(ex.targets(), [tmp.path().join("alpha")]);
        ex.perform(Action::ToggleVisual);
        assert!(ex.is_visual());
        ex.perform(Action::MoveDown);
        ex.perform(Action::MoveDown);
        assert_eq!(ex.visual_range(), Some(0..=2));
        assert_eq!(ex.targets().len(), 3);
        ex.perform(Action::First);
        assert_eq!(ex.visual_range(), Some(0..=0));
        ex.perform(Action::ToggleVisual);
        assert!(!ex.is_visual());
    }

    #[test]
    fn navigating_leaves_visual_mode() {
        let tmp = tree();
        let mut ex = explorer_at(tmp.path());
        ex.toggle_visual();
        ex.perform(Action::Open);
        assert!(!ex.is_visual());
    }

    #[test]
    fn navigate_to_and_reveal() {
        let tmp = tree();
        let mut ex = explorer_at(tmp.path());
        ex.navigate_to(tmp.path().join("alpha"), Some("notes.txt".into()));
        ex.settle();
        assert_eq!(ex.current.dir, Some(tmp.path().join("alpha")));
        assert_eq!(ex.current.selected_entry().unwrap().name, "notes.txt");
        assert_eq!(ex.parent.selected_entry().unwrap().name, "alpha");

        ex.reveal(&tmp.path().join("readme.md"));
        ex.settle();
        assert_eq!(ex.current.dir.as_deref(), Some(tmp.path()));
        assert_eq!(ex.current.selected_entry().unwrap().name, "readme.md");
    }

    #[test]
    fn refresh_keeps_selection_and_follows_renames() {
        let tmp = tree();
        let mut ex = explorer_at(tmp.path());
        ex.perform(Action::Last);
        assert_eq!(ex.current.selected_entry().unwrap().name, "readme.md");
        fs::rename(tmp.path().join("readme.md"), tmp.path().join("README.txt")).unwrap();
        ex.refresh(Some("README.txt".into()));
        // Old rows stay visible while re-listing.
        assert_eq!(ex.current.entries.len(), 3);
        ex.settle();
        assert_eq!(ex.current.selected_entry().unwrap().name, "README.txt");
    }

    #[test]
    fn refresh_after_delete_falls_back_to_a_neighbour() {
        let tmp = tree();
        let mut ex = explorer_at(tmp.path());
        ex.perform(Action::MoveDown);
        assert_eq!(ex.current.selected_entry().unwrap().name, "beta");
        // Let the child listing of beta finish first: on Windows a folder
        // still open in a worker lingers as "delete pending".
        ex.settle();
        fs::remove_dir(tmp.path().join("beta")).unwrap();
        ex.refresh(None);
        ex.settle();
        assert_eq!(names(&ex.current), ["alpha", "readme.md"]);
        assert_eq!(ex.current.selected_entry().unwrap().name, "readme.md");
    }

    #[test]
    fn drag_carries_the_visual_range() {
        let tmp = tree();
        let mut ex = explorer_at(tmp.path());
        assert_eq!(
            ex.drag_paths(ColumnRole::Current, 2),
            [tmp.path().join("readme.md")]
        );
        ex.toggle_visual();
        ex.perform(Action::MoveDown);
        assert_eq!(ex.drag_paths(ColumnRole::Current, 1).len(), 2);
        assert_eq!(
            ex.drag_paths(ColumnRole::Current, 2),
            [tmp.path().join("readme.md")]
        );
    }
}
