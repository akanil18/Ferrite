//! Miller-column explorer: state and navigation (no painting here; see
//! [`view`]).
//!
//! Three columns (parent, current, child) plus a file preview. Navigating
//! shifts columns instead of re-listing: going up turns the parent listing
//! into the current one, opening turns the child into the current one.

pub mod view;

use std::path::{Path, PathBuf};

use ferrite_core::entry::Entry;
use ferrite_core::jobs::JobHandle;
use ferrite_core::listing::ListingMsg;
use ferrite_preview::text::Preview;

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
}

impl Column {
    fn load(workers: &mut Workers, dir: PathBuf, want: Option<String>) -> Self {
        Self {
            job: Some(workers.submit(Command::ListDir(dir.clone()))),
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

    fn selected_name(&self) -> Option<&str> {
        self.selected_entry().map(|e| e.name.as_str())
    }

    fn position_of(&self, name: &str) -> Option<usize> {
        self.entries.iter().position(|e| e.name == name)
    }

    /// Applies a listing message. Returns true if the selected entry changed.
    fn apply(&mut self, msg: ListingMsg) -> bool {
        let before = self.selected_name().map(str::to_owned);
        match msg {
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
                self.selected = found.or((!self.entries.is_empty()).then_some(0));
                self.scroll_to_selected = true;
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

/// Text preview of the selected file.
#[derive(Debug)]
pub struct FilePreview {
    pub path: PathBuf,
    pub entry: Entry,
    /// `None` while loading.
    pub content: Option<Preview>,
    job: Option<JobHandle>,
}

/// Which column a click landed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnRole {
    Parent,
    Current,
    Child,
}

pub struct Explorer {
    pub parent: Column,
    pub current: Column,
    pub child: Column,
    /// Set while a file is selected.
    pub preview: Option<FilePreview>,
    /// Rows visible in the current column, for PageUp/PageDown.
    pub page_rows: usize,
    workers: Workers,
}

impl Explorer {
    pub fn new(mut workers: Workers, start: PathBuf) -> Self {
        let parent = match (start.parent(), dir_name(&start)) {
            (Some(up), name) => Column::load(&mut workers, up.to_path_buf(), Some(name)),
            (None, _) => Column::default(),
        };
        let current = Column::load(&mut workers, start, None);
        Self {
            parent,
            current,
            child: Column::default(),
            preview: None,
            page_rows: 10,
            workers,
        }
    }

    /// Applies all pending worker events. Call once per frame.
    pub fn poll(&mut self) {
        while let Some(event) = self.workers.try_recv() {
            self.handle(event);
        }
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Listing { job, msg } => {
                if self.current.job_id() == Some(job) {
                    if self.current.apply(msg) {
                        self.selection_changed();
                    }
                } else if self.parent.job_id() == Some(job) {
                    self.parent.apply(msg);
                } else if self.child.job_id() == Some(job) {
                    self.child.apply(msg);
                }
            }
            Event::Preview { job, preview } => {
                if let Some(p) = &mut self.preview
                    && p.job.as_ref().map(JobHandle::id) == Some(job)
                {
                    p.content = Some(preview);
                    p.job = None;
                }
            }
        }
    }

    pub fn perform(&mut self, action: Action) {
        let page = self.page_rows.max(1) as isize;
        let moved = match action {
            Action::MoveDown => self.current.move_by(1),
            Action::MoveUp => self.current.move_by(-1),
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
        };
        if moved {
            self.selection_changed();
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
        let Some(here) = self.current.dir.clone() else {
            return false;
        };
        let Some(up) = here.parent().map(Path::to_path_buf) else {
            return false;
        };
        self.child = std::mem::take(&mut self.current);
        self.current = std::mem::take(&mut self.parent);
        if self.current.dir.as_deref() != Some(up.as_path()) {
            self.current = Column::load(&mut self.workers, up.clone(), None);
        }
        self.current.select_name(dir_name(&here));
        self.parent = match up.parent() {
            Some(grand) => {
                Column::load(&mut self.workers, grand.to_path_buf(), Some(dir_name(&up)))
            }
            None => Column::default(),
        };
        self.selection_changed();
        true
    }

    /// Opens the selected folder. Returns false if a file (or nothing) is selected.
    pub fn open(&mut self) -> bool {
        let Some(entry) = self.current.selected_entry() else {
            return false;
        };
        if !entry.is_dir() {
            return false;
        }
        let Some(target) = self.current.selected_path() else {
            return false;
        };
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
            self.preview = None;
            return;
        };
        if entry.is_dir() {
            self.preview = None;
            if self.child.dir.as_deref() != Some(path.as_path()) {
                self.child = Column::load(&mut self.workers, path, None);
            }
        } else {
            self.child = Column::default();
            if self.preview.as_ref().map(|p| p.path.as_path()) != Some(path.as_path()) {
                self.preview = Some(FilePreview {
                    job: Some(self.workers.submit(Command::PreviewText(path.clone()))),
                    path,
                    entry,
                    content: None,
                });
            }
        }
    }

    /// True while any column or the preview is still loading.
    pub fn is_busy(&self) -> bool {
        self.parent.is_loading()
            || self.current.is_loading()
            || self.child.is_loading()
            || self.preview.as_ref().is_some_and(|p| p.content.is_none())
    }

    /// Blocks until all jobs finish. For tests only; never call from the UI.
    #[cfg(test)]
    fn settle(&mut self) {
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
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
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
        let Some(Preview::Text { lines, .. }) = &preview.content else {
            panic!("expected text, got {:?}", preview.content);
        };
        assert_eq!(lines, &["first line", "second line"]);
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
        // Answer for a job nobody owns any more.
        ex.handle(Event::Listing {
            job: 9_999,
            msg: ListingMsg::Done(Vec::new()),
        });
        assert_eq!(names(&ex.current), ["alpha", "beta", "readme.md"]);
    }

    #[test]
    fn scroll_into_view_math() {
        assert_eq!(scroll_into_view(0, 52.0, 0.0, 520.0), None);
        assert_eq!(scroll_into_view(9, 52.0, 0.0, 520.0), None);
        assert_eq!(scroll_into_view(10, 52.0, 0.0, 520.0), Some(52.0));
        assert_eq!(scroll_into_view(2, 52.0, 200.0, 520.0), Some(104.0));
    }
}
