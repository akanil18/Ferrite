//! The application controller: owns the explorer and all overlays, routes
//! input by mode, and draws a frame. The `ferrite` binary only wraps this in
//! an `eframe::App`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use egui::{Context, Key, Modifiers, Order, Rect, Ui, UiBuilder, pos2, vec2};
use ferrite_core::format::format_count;

use crate::actions::Action;
use crate::chrome::{self, Mode, Shell};
use crate::explorer::{ColumnStatus, Explorer, VisibleRow, view};
use crate::file_ops::{FileOps, Finished, Request};
use crate::hints::{self, HintInput};
use crate::jump_view::{self, JumpView};
use crate::keymap::Keymap;
use crate::palette::{self, Outcome as PickerOutcome, Picker};
use crate::path_edit::{self, PathEdit};
use crate::rename_view::{self, RenameSession};
use crate::search_view::{self, IndexStatus, SearchView};
use crate::theme;
use crate::timeline_view::TimelineView;
use crate::toast::Toasts;
use crate::workers::{Command, Workers};
use ferrite_core::frecency::Frecency;
use ferrite_core::ops::{Op, unique_destination};
use ferrite_index::service::{IndexHandle, Response};

/// Waiting for the letter after `m` or `'`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending {
    SetMark,
    JumpToMark,
}

/// Files copied or cut, waiting for a paste.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clipboard {
    pub paths: Vec<PathBuf>,
    pub cut: bool,
}

/// Hint mode: labels over every visible row.
struct HintMode {
    labels: Vec<String>,
    rows: Vec<VisibleRow>,
    typed: String,
}

fn now_secs() -> i64 {
    ferrite_index::service::now_secs()
}

fn today_start() -> i64 {
    ferrite_core::time::local_day_start(now_secs())
}

/// File name equality as the platform's file system sees it.
fn same_name(a: &str, b: &str) -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        a.to_lowercase() == b.to_lowercase()
    } else {
        a == b
    }
}

pub struct FerriteApp {
    pub explorer: Explorer,
    pub keymap: Keymap,
    pub shell: Shell,
    pub toasts: Toasts,
    pub marks: BTreeMap<char, PathBuf>,
    home: Option<PathBuf>,
    shown_dir: Option<PathBuf>,
    palette: Option<Picker<Action>>,
    path_edit: Option<PathEdit>,
    hints: Option<HintMode>,
    pending: Option<Pending>,
    pub file_ops: FileOps,
    pub clipboard: Option<Clipboard>,
    rename: Option<RenameSession>,
    index: Option<IndexHandle>,
    index_status: IndexStatus,
    search: Option<SearchView>,
    jump: Option<JumpView>,
    timeline: Option<TimelineView>,
    timeline_active: bool,
    pub frecency: Frecency,
    /// Where frecency is saved, and whether it changed since.
    frecency_file: Option<PathBuf>,
    frecency_dirty: bool,
    frecency_saved_at: f64,
    /// Actions to run on the next frame (debug startup scripting).
    queued: Vec<Action>,
}

impl FerriteApp {
    /// `waker` is called from worker threads when results arrive.
    pub fn new(
        waker: impl Fn() + Send + Sync + 'static,
        start: PathBuf,
        home: Option<PathBuf>,
    ) -> Self {
        Self::with_workers(Workers::new(waker), start, home)
    }

    /// Like [`FerriteApp::new`] with prepared workers (tests use a fake trash).
    pub fn with_workers(workers: Workers, start: PathBuf, home: Option<PathBuf>) -> Self {
        Self {
            explorer: Explorer::new(workers, start),
            keymap: Keymap::default(),
            shell: Shell::default(),
            toasts: Toasts::default(),
            marks: BTreeMap::new(),
            home,
            shown_dir: None,
            palette: None,
            path_edit: None,
            hints: None,
            pending: None,
            file_ops: FileOps::default(),
            clipboard: None,
            rename: None,
            index: None,
            index_status: IndexStatus::default(),
            search: None,
            jump: None,
            timeline: None,
            timeline_active: false,
            frecency: Frecency::default(),
            frecency_file: None,
            frecency_dirty: false,
            frecency_saved_at: 0.0,
            queued: Vec::new(),
        }
    }

    /// Connects the search index (started by the binary).
    pub fn set_index(&mut self, index: IndexHandle) {
        self.index = Some(index);
    }

    /// Uses `frecency` (loaded at startup), saving changes to `file`.
    pub fn set_frecency(&mut self, frecency: Frecency, file: Option<PathBuf>) {
        self.frecency = frecency;
        self.frecency_file = file;
    }

    /// Writes state that is saved lazily. Called on exit (blocking is fine).
    pub fn save_now(&mut self) {
        if let (true, Some(file)) = (self.frecency_dirty, &self.frecency_file) {
            if let Err(err) =
                ferrite_core::config::write_atomic(file, self.frecency.to_toml().as_bytes())
            {
                eprintln!("ferrite: could not save {}: {err}", file.display());
            }
            self.frecency_dirty = false;
        }
    }

    /// Saves frecency on a worker at most every few seconds.
    fn save_later(&mut self, time: f64) {
        const SAVE_EVERY_SECS: f64 = 5.0;
        if !self.frecency_dirty || time - self.frecency_saved_at < SAVE_EVERY_SECS {
            return;
        }
        if let Some(path) = self.frecency_file.clone() {
            let bytes = self.frecency.to_toml().into_bytes();
            drop(
                self.explorer
                    .workers_mut()
                    .submit(Command::WriteFile { path, bytes }),
            );
        }
        self.frecency_dirty = false;
        self.frecency_saved_at = time;
    }

    /// Queues actions by id (comma separated) to run on the next frame.
    /// Used by debug builds for scripted screenshots: `FERRITE_ACTIONS`.
    pub fn queue_actions(&mut self, ids: &str) {
        self.queued
            .extend(ids.split(',').filter_map(|id| Action::from_id(id.trim())));
    }

    /// One frame: apply results, handle input, draw.
    pub fn ui(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.pump();
        for action in std::mem::take(&mut self.queued) {
            self.dispatch(action);
        }
        self.handle_input(&ctx);
        self.sync_shell();

        let layout = chrome::begin(ui, &self.shell);
        if layout.breadcrumb_clicked && self.path_edit.is_none() {
            self.dispatch(Action::EditPath);
        }
        match layout.tab_clicked {
            Some(0) => self.timeline_active = false,
            Some(_) => self.timeline_active = self.timeline.is_some(),
            None => {}
        }
        self.path_bar(ui, layout.path_bar);

        let mut body = ui.new_child(UiBuilder::new().max_rect(layout.body));
        body.set_clip_rect(layout.body);
        if let (true, Some(timeline)) = (self.timeline_active, &mut self.timeline) {
            if let Some(path) = timeline.ui(&mut body, layout.body, self.home.as_deref()) {
                self.timeline_active = false;
                self.explorer.reveal(&path);
            }
        } else {
            view::show(&mut body, &mut self.explorer);
            self.rename_ui(&mut body, layout.body);
        }
        self.paint_hints(&ctx);
        chrome::end(ui, &layout);

        self.palette_ui(&ctx, ui.max_rect());
        self.search_ui(&ctx, ui.max_rect());
        self.jump_ui(&ctx, ui.max_rect());
        self.save_later(ctx.input(|i| i.time));
        self.toasts.show(&ctx, layout.body);
    }

    /// Applies worker results and starts queued file operations.
    fn pump(&mut self) {
        for event in self.explorer.poll() {
            let event = match self.file_ops.handle(event) {
                Ok(done) => {
                    self.finished(done, true);
                    continue;
                }
                Err(event) => event,
            };
            if let Some(edit) = &mut self.path_edit {
                let _ = edit.handle(event);
            }
        }
        if let Some(drop) = self.explorer.take_drop() {
            self.file_ops.request(Request::Transfer {
                sources: drop.paths,
                dest: drop.dest,
                copy: drop.copy,
            });
        }
        if let Some(done) = self.file_ops.pump(self.explorer.workers_mut()) {
            self.finished(done, false);
        }
        self.pump_index();
    }

    fn pump_index(&mut self) {
        let Some(index) = &mut self.index else { return };
        while let Some(response) = index.try_recv() {
            match response {
                Response::Progress { records, done } => {
                    self.index_status = IndexStatus { records, done };
                    // Re-run what is on screen so it reflects the new data.
                    if let Some(search) = &mut self.search {
                        search.refresh(index, true);
                    }
                    if let (Some(timeline), true) = (&mut self.timeline, done) {
                        timeline.request(index, today_start());
                    }
                }
                Response::Search {
                    id,
                    hits,
                    total,
                    elapsed,
                } => {
                    if let Some(search) = &mut self.search {
                        search.receive(id, hits, total, elapsed);
                    }
                }
                Response::Recent { id, files } => {
                    if let Some(timeline) = &mut self.timeline {
                        timeline.receive(id, files);
                    }
                }
            }
        }
    }

    fn finished(&mut self, done: Finished, changed: bool) {
        match done.message {
            Ok(text) => self.toasts.info(text),
            Err(text) => self.toasts.error(text),
        }
        if changed {
            self.explorer.exit_visual();
            self.explorer.refresh(done.select);
        }
    }

    // -- Input ---------------------------------------------------------------

    fn handle_input(&mut self, ctx: &Context) {
        if self.palette.is_some()
            || self.path_edit.is_some()
            || self.search.is_some()
            || self.jump.is_some()
        {
            return; // they read their own keys while drawing
        }
        if let Some(session) = &mut self.rename {
            let outcome = session.handle_input(ctx);
            self.rename_outcome(outcome);
            return;
        }
        if self.hints.is_some() {
            self.hint_input(ctx);
            return;
        }
        if let Some(pending) = self.pending {
            self.pending_input(ctx, pending);
            return;
        }
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let actions = ctx.input_mut(|i| self.keymap.take_actions(i));
        if !actions.is_empty() {
            // The key that opened a text popup ("/", "z") must not be typed
            // into it.
            ctx.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Text(_))));
        }
        for action in actions {
            self.dispatch(action);
        }
    }

    /// Navigation inside the Timeline tab. Returns false for actions it
    /// leaves to the explorer.
    fn timeline_action(&mut self, action: Action) -> bool {
        let page = self.explorer.page_rows.max(1) as isize;
        let Some(timeline) = &mut self.timeline else {
            return false;
        };
        match action {
            Action::MoveDown => timeline.move_by(1),
            Action::MoveUp => timeline.move_by(-1),
            Action::PageDown => timeline.move_by(page),
            Action::PageUp => timeline.move_by(-page),
            Action::First => timeline.move_by(isize::MIN / 2),
            Action::Last => timeline.move_by(isize::MAX / 2),
            Action::Open => {
                if let Some(path) = timeline.selected_path() {
                    self.timeline_active = false;
                    self.explorer.reveal(&path);
                }
            }
            Action::Cancel | Action::Parent | Action::Timeline => self.close_timeline(),
            _ => return false,
        }
        true
    }

    fn open_timeline(&mut self) {
        let Some(index) = &mut self.index else {
            self.toasts
                .error("The timeline needs the file index, which is off");
            return;
        };
        let timeline = self.timeline.get_or_insert_with(TimelineView::default);
        timeline.request(index, today_start());
        self.timeline_active = true;
    }

    fn close_timeline(&mut self) {
        self.timeline = None;
        self.timeline_active = false;
    }

    /// Runs an action (from a key, the palette, or a test).
    pub fn dispatch(&mut self, action: Action) {
        if self.timeline_active && self.timeline_action(action) {
            return;
        }
        match action {
            Action::CommandPalette => self.palette = Some(Picker::new("Type a command…")),
            Action::EditPath => {
                let start = self.explorer.current.dir.clone().unwrap_or_default();
                self.path_edit = Some(PathEdit::new(&start));
            }
            Action::HintJump => self.start_hints(),
            Action::SetMark => self.pending = Some(Pending::SetMark),
            Action::JumpToMark => self.pending = Some(Pending::JumpToMark),
            Action::Cancel => {
                self.explorer.exit_visual();
                self.pending = None;
                self.hints = None;
            }
            Action::Undo => self.file_ops.request(Request::Undo),
            Action::Redo => self.file_ops.request(Request::Redo),
            Action::Copy | Action::Cut => self.copy(action == Action::Cut),
            Action::Paste => self.paste(),
            Action::Trash => self.trash(),
            Action::BulkRename => self.start_rename(),
            Action::NewFolder => self.new_folder(),
            Action::Compress => self.compress(),
            Action::Refresh => self.explorer.refresh(None),
            Action::Search => {
                if self.index.is_some() {
                    self.search = Some(SearchView::default());
                } else {
                    self.toasts
                        .error("Search needs the file index, which is off");
                }
            }
            Action::FrecencyJump => self.jump = Some(JumpView::default()),
            Action::Timeline => self.open_timeline(),
            other => self.explorer.perform(other),
        }
    }

    // -- File operations -----------------------------------------------------

    /// Names in the current folder (as listed), to pick free names without
    /// touching the disk. The worker still refuses to overwrite anything.
    fn current_names(&self) -> Vec<String> {
        self.explorer
            .current
            .entries
            .iter()
            .map(|e| e.name.clone())
            .collect()
    }

    fn free_path(&self, name: &str) -> Option<PathBuf> {
        let dir = self.explorer.current.dir.clone()?;
        let names = self.current_names();
        Some(unique_destination(&dir, name, |p| {
            p.file_name()
                .is_some_and(|n| names.iter().any(|e| same_name(e, &n.to_string_lossy())))
        }))
    }

    fn copy(&mut self, cut: bool) {
        let paths = self.explorer.targets();
        if paths.is_empty() {
            return;
        }
        let what = format_count(paths.len(), "item", "items");
        self.toasts.info(if cut {
            format!("Cut {what}: paste to move")
        } else {
            format!("Copied {what}: paste to copy")
        });
        self.clipboard = Some(Clipboard { paths, cut });
        self.explorer.exit_visual();
    }

    fn paste(&mut self) {
        let (Some(clip), Some(dest)) = (&self.clipboard, &self.explorer.current.dir) else {
            return;
        };
        self.file_ops.request(Request::Transfer {
            sources: clip.paths.clone(),
            dest: dest.clone(),
            copy: !clip.cut,
        });
        if clip.cut {
            self.clipboard = None;
        }
    }

    fn trash(&mut self) {
        let ops: Vec<Op> = self
            .explorer
            .targets()
            .into_iter()
            .map(|path| Op::Trash { path })
            .collect();
        self.file_ops.request(Request::Run {
            ops,
            label: None,
            select: None,
        });
    }

    fn new_folder(&mut self) {
        let Some(path) = self.free_path("New folder") else {
            return;
        };
        let select = path.file_name().map(|n| n.to_string_lossy().into_owned());
        self.file_ops.request(Request::Run {
            ops: vec![Op::CreateDir { path }],
            label: None,
            select,
        });
    }

    fn compress(&mut self) {
        let sources = self.explorer.targets();
        let name = match sources.as_slice() {
            [one] => format!(
                "{}.zip",
                one.file_stem()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            ),
            _ => "Archive.zip".to_owned(),
        };
        let Some(dest) = self.free_path(&name).filter(|_| !sources.is_empty()) else {
            return;
        };
        self.file_ops.request(Request::Run {
            ops: vec![Op::Zip { sources, dest }],
            label: None,
            select: None,
        });
    }

    fn start_rename(&mut self) {
        let current = &self.explorer.current;
        let (Some(dir), Some(selected)) = (current.dir.clone(), current.selected) else {
            return;
        };
        let range = self.explorer.visual_range().unwrap_or(selected..=selected);
        let focus = selected - range.start();
        let old: Vec<String> = range
            .filter_map(|i| current.entries.get(i))
            .map(|e| e.name.clone())
            .collect();
        if old.is_empty() {
            return;
        }
        self.rename = Some(RenameSession::new(dir, old, self.current_names(), focus));
    }

    fn rename_outcome(&mut self, outcome: rename_view::Outcome) {
        match outcome {
            rename_view::Outcome::Editing => {}
            rename_view::Outcome::Cancel => self.rename = None,
            rename_view::Outcome::Apply { ops, count, select } => {
                self.rename = None;
                let label = (count > 1).then(|| format!("Renamed {count} items"));
                self.file_ops.request(Request::Run { ops, label, select });
            }
        }
    }

    fn rename_ui(&mut self, ui: &mut Ui, body: Rect) {
        let Some(session) = &mut self.rename else {
            return;
        };
        let col_w = view::column_width(body.width());
        let rect = Rect::from_min_max(pos2(body.left() + 2.0 * col_w, body.top()), body.max);
        session.ui(ui, rect);
    }

    /// Typed characters since the last frame (letters, digits, symbols).
    fn typed_chars(ctx: &Context) -> Vec<char> {
        ctx.input(|i| {
            i.events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::Text(t) => Some(t.chars().collect::<Vec<_>>()),
                    _ => None,
                })
                .flatten()
                .collect()
        })
    }

    fn pending_input(&mut self, ctx: &Context, pending: Pending) {
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            self.pending = None;
            return;
        }
        let Some(letter) = Self::typed_chars(ctx)
            .into_iter()
            .find(|c| c.is_alphanumeric())
        else {
            return;
        };
        self.pending = None;
        match pending {
            Pending::SetMark => self.set_mark(letter),
            Pending::JumpToMark => self.jump_to_mark(letter),
        }
    }

    pub fn set_mark(&mut self, letter: char) {
        let target = self
            .explorer
            .current
            .selected_path()
            .or_else(|| self.explorer.current.dir.clone());
        if let Some(path) = target {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            self.toasts.info(format!("Mark '{letter}' set on {name}"));
            self.marks.insert(letter, path);
        }
    }

    pub fn jump_to_mark(&mut self, letter: char) {
        match self.marks.get(&letter).cloned() {
            Some(path) => self.explorer.reveal(&path),
            None => self.toasts.error(format!("No mark '{letter}'")),
        }
    }

    fn start_hints(&mut self) {
        let rows: Vec<VisibleRow> = self.explorer.visible.clone();
        if rows.is_empty() {
            return;
        }
        self.hints = Some(HintMode {
            labels: hints::labels(rows.len(), hints::HINT_KEYS),
            rows,
            typed: String::new(),
        });
    }

    fn hint_input(&mut self, ctx: &Context) {
        let (esc, backspace) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::Escape),
                i.consume_key(Modifiers::NONE, Key::Backspace),
            )
        });
        let Some(mode) = &mut self.hints else { return };
        if esc {
            self.hints = None;
            return;
        }
        if backspace {
            mode.typed.pop();
        }
        for c in Self::typed_chars(ctx) {
            mode.typed.push(c.to_ascii_lowercase());
            match hints::resolve(&mode.labels, &mode.typed) {
                HintInput::Jump(i) => {
                    let row = mode.rows[i];
                    self.hints = None;
                    self.explorer.click(row.role, row.index);
                    return;
                }
                HintInput::Pending => {}
                HintInput::NoMatch => {
                    mode.typed.pop();
                }
            }
        }
    }

    // -- Drawing -------------------------------------------------------------

    fn path_bar(&mut self, ui: &mut Ui, bar: Rect) {
        let Some(edit) = &mut self.path_edit else {
            return;
        };
        let outcome = edit.ui(ui, bar, self.explorer.workers_mut(), self.home.as_deref());
        match outcome {
            path_edit::Outcome::Editing => {}
            path_edit::Outcome::Cancel => self.path_edit = None,
            path_edit::Outcome::Navigate { dir, select } => {
                self.path_edit = None;
                self.explorer.navigate_to(dir, select);
            }
        }
    }

    fn palette_ui(&mut self, ctx: &Context, screen: Rect) {
        let Some(picker) = &mut self.palette else {
            return;
        };
        let items = palette::action_items(Action::ALL);
        let keymap = &self.keymap;
        match picker.ui(ctx, screen, &items, |a| palette::shortcut_label(keymap, a)) {
            PickerOutcome::Open => {}
            PickerOutcome::Close => self.palette = None,
            PickerOutcome::Run(action) => {
                self.palette = None;
                self.dispatch(action);
            }
        }
    }

    fn search_ui(&mut self, ctx: &Context, screen: Rect) {
        let (Some(search), Some(index)) = (&mut self.search, &mut self.index) else {
            return;
        };
        match search.ui(ctx, screen, index, self.index_status, self.home.as_deref()) {
            search_view::Outcome::Open => {}
            search_view::Outcome::Close => self.search = None,
            search_view::Outcome::Reveal(path) => {
                self.search = None;
                self.timeline_active = false;
                self.explorer.reveal(&path);
            }
        }
    }

    fn jump_ui(&mut self, ctx: &Context, screen: Rect) {
        let Some(jump) = &mut self.jump else { return };
        match jump.ui(
            ctx,
            screen,
            &self.frecency,
            now_secs(),
            self.home.as_deref(),
        ) {
            jump_view::Outcome::Open => {}
            jump_view::Outcome::Close => self.jump = None,
            jump_view::Outcome::Jump(dir) => {
                self.jump = None;
                self.timeline_active = false;
                self.explorer.navigate_to(dir, None);
            }
        }
    }

    fn paint_hints(&self, ctx: &Context) {
        let Some(mode) = &self.hints else { return };
        let painter = ctx.layer_painter(egui::LayerId::new(
            Order::Foreground,
            egui::Id::new("ferrite_hints"),
        ));
        let font = theme::mono_medium_font(theme::BADGE_FONT_SIZE + 1.0);
        for (label, row) in mode.labels.iter().zip(&mode.rows) {
            if !label.starts_with(&mode.typed) {
                continue;
            }
            let galley = painter.layout_no_wrap(label.to_uppercase(), font.clone(), theme::BG_APP);
            let size = galley.size() + vec2(12.0, 6.0);
            let rect = Rect::from_min_size(
                pos2(row.rect.left() + 4.0, row.rect.center().y - size.y / 2.0),
                size,
            );
            painter.rect_filled(rect, 6, theme::EMBER);
            painter.galley(rect.center() - galley.size() / 2.0, galley, theme::BG_APP);
            if !mode.typed.is_empty() {
                let typed_w = rect.width() * mode.typed.len() as f32 / label.len() as f32;
                painter.rect_filled(
                    Rect::from_min_size(rect.min, vec2(typed_w, rect.height())),
                    6,
                    theme::with_opacity(theme::BG_APP, 0.35),
                );
            }
        }
    }

    /// Mirrors state into the title, path and status bars.
    fn sync_shell(&mut self) {
        let current = &self.explorer.current;
        if current.dir != self.shown_dir {
            self.shown_dir = current.dir.clone();
            if let Some(dir) = &current.dir {
                self.frecency.visit(&dir.to_string_lossy(), now_secs());
                self.frecency_dirty = true;
            }
            let crumbs = current
                .dir
                .as_deref()
                .map(|d| ferrite_core::paths::breadcrumb(d, self.home.as_deref()))
                .unwrap_or_default();
            self.shell.tabs = vec![crumbs.last().cloned().unwrap_or_default()];
            self.shell.breadcrumb = crumbs;
        }
        self.shell.tabs.truncate(1);
        if self.timeline.is_some() {
            self.shell.tabs.push("Timeline".to_owned());
        }
        self.shell.active_tab = usize::from(self.timeline_active && self.timeline.is_some());
        self.shell.mode = if self.explorer.is_visual() {
            Mode::Visual
        } else {
            Mode::Normal
        };
        self.shell.path_editing = self.path_edit.is_some();
        self.shell.busy = self.explorer.is_busy() || self.file_ops.is_busy();

        let count = format_count(current.entries.len(), "item", "items");
        self.shell.status = if let (true, Some(t)) = (self.timeline_active, &self.timeline) {
            t.status()
        } else if self.rename.is_some() {
            "Bulk rename   ·   :w or Ctrl+S applies   ·   Esc, :q cancels".to_owned()
        } else if self.file_ops.is_busy() {
            "Working…".to_owned()
        } else if self.hints.is_some() {
            "Type a hint label to jump   ·   Esc cancels".to_owned()
        } else if let Some(p) = self.pending {
            match p {
                Pending::SetMark => "Set mark: press a letter   ·   Esc cancels".to_owned(),
                Pending::JumpToMark => "Jump to mark: press a letter   ·   Esc cancels".to_owned(),
            }
        } else if let Some(range) = self.explorer.visual_range() {
            format!("{count}   ·   {} selected", range.count())
        } else {
            match &current.status {
                ColumnStatus::Loading => "Loading…".to_owned(),
                ColumnStatus::Streaming => format!("{count} so far…"),
                ColumnStatus::Failed(err) => format!("Can't read this folder: {err}"),
                ColumnStatus::Ready | ColumnStatus::Unused => {
                    format!("{count}   ·   Ctrl+K commands   f jump   / search")
                }
            }
        };
    }

    #[cfg(test)]
    pub(crate) fn settle(&mut self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            self.pump();
            if !self.explorer.is_busy() && !self.file_ops.is_busy() {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn tree() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("alpha")).unwrap();
        fs::create_dir(tmp.path().join("beta")).unwrap();
        fs::write(tmp.path().join("readme.md"), "hi").unwrap();
        tmp
    }

    fn app_at(path: &std::path::Path) -> FerriteApp {
        let mut app = FerriteApp::new(|| {}, path.to_path_buf(), None);
        app.settle();
        app
    }

    #[test]
    fn marks_remember_and_jump() {
        let tmp = tree();
        let mut app = app_at(tmp.path());
        app.explorer.perform(Action::Last);
        app.set_mark('a');
        assert_eq!(app.marks[&'a'], tmp.path().join("readme.md"));
        app.explorer.navigate_to(tmp.path().join("alpha"), None);
        app.settle();
        app.jump_to_mark('a');
        app.settle();
        assert_eq!(app.explorer.current.dir.as_deref(), Some(tmp.path()));
        assert_eq!(
            app.explorer.current.selected_entry().unwrap().name,
            "readme.md"
        );
        app.jump_to_mark('z');
        assert_eq!(app.toasts.last(), Some("No mark 'z'"));
    }

    /// An app over `tree()` whose deletes go to a separate fake trash.
    fn app_with_trash() -> (tempfile::TempDir, tempfile::TempDir, FerriteApp) {
        let tmp = tree();
        let trash_dir = tempfile::tempdir().unwrap();
        let workers = Workers::new(|| {}).with_trash(ferrite_core::ops::FolderTrash {
            dir: trash_dir.path().to_path_buf(),
        });
        let mut app = FerriteApp::with_workers(workers, tmp.path().to_path_buf(), None);
        app.settle();
        (tmp, trash_dir, app)
    }

    fn names(app: &FerriteApp) -> Vec<String> {
        app.current_names()
    }

    fn selected(app: &FerriteApp) -> String {
        app.explorer.current.selected_entry().unwrap().name.clone()
    }

    #[test]
    fn trash_undo_and_redo() {
        let (tmp, _trash, mut app) = app_with_trash();
        app.dispatch(Action::MoveDown); // beta
        app.settle();
        app.dispatch(Action::Trash);
        app.settle();
        assert_eq!(names(&app), ["alpha", "readme.md"]);
        assert_eq!(app.toasts.last(), Some("Moved beta to the trash"));
        app.dispatch(Action::Undo);
        app.settle();
        assert_eq!(names(&app), ["alpha", "beta", "readme.md"]);
        assert_eq!(selected(&app), "beta");
        let dir = tmp
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            app.toasts.last(),
            Some(format!("Undone: beta is back in {dir}").as_str())
        );
        app.dispatch(Action::Redo);
        app.settle();
        assert_eq!(names(&app), ["alpha", "readme.md"]);
    }

    #[test]
    fn copy_paste_and_cut_paste() {
        let (tmp, _trash, mut app) = app_with_trash();
        app.dispatch(Action::Last); // readme.md
        app.dispatch(Action::Copy);
        app.dispatch(Action::Paste);
        app.settle();
        assert_eq!(
            names(&app),
            ["alpha", "beta", "readme (copy).md", "readme.md"]
        );
        assert_eq!(selected(&app), "readme (copy).md");

        app.dispatch(Action::Cut);
        app.explorer.navigate_to(tmp.path().join("alpha"), None);
        app.settle();
        app.dispatch(Action::Paste);
        app.settle();
        assert_eq!(names(&app), ["readme (copy).md"]);
        assert!(app.clipboard.is_none());
        app.dispatch(Action::Undo);
        app.settle();
        assert!(tmp.path().join("readme (copy).md").exists());
    }

    #[test]
    fn new_folder_and_compress() {
        let (tmp, _trash, mut app) = app_with_trash();
        app.dispatch(Action::NewFolder);
        app.settle();
        assert_eq!(selected(&app), "New folder");
        app.dispatch(Action::NewFolder);
        app.settle();
        assert_eq!(selected(&app), "New folder (copy)");
        app.dispatch(Action::Compress);
        app.settle();
        assert!(tmp.path().join("New folder (copy).zip").is_file());
        app.dispatch(Action::Undo);
        app.settle();
        assert!(!tmp.path().join("New folder (copy).zip").exists());
    }

    #[test]
    fn bulk_rename_applies_and_undoes() {
        let (tmp, _trash, mut app) = app_with_trash();
        app.dispatch(Action::ToggleVisual);
        app.dispatch(Action::MoveDown); // alpha..beta
        app.dispatch(Action::BulkRename);
        let session = app.rename.as_mut().expect("rename session");
        assert_eq!(session.old, ["alpha", "beta"]);
        session.editor.caret_on_every_line();
        session.editor.insert("-2");
        let outcome = session.apply();
        app.rename_outcome(outcome);
        app.settle();
        assert_eq!(names(&app), ["alpha-2", "beta-2", "readme.md"]);
        assert_eq!(selected(&app), "beta-2");
        assert_eq!(app.toasts.last(), Some("Renamed 2 items"));
        app.dispatch(Action::Undo);
        app.settle();
        assert!(tmp.path().join("alpha").is_dir());
        assert_eq!(app.toasts.last(), Some("Undone: Renamed 2 items"));
    }

    /// Pumps until `done` holds (index answers arrive asynchronously).
    fn pump_until(app: &mut FerriteApp, mut done: impl FnMut(&FerriteApp) -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !done(app) {
            assert!(std::time::Instant::now() < deadline, "timed out");
            std::thread::sleep(std::time::Duration::from_millis(10));
            app.pump();
        }
    }

    fn indexed_app() -> (tempfile::TempDir, FerriteApp) {
        let tmp = tree();
        fs::write(tmp.path().join("alpha/annual-report.pdf"), "pdf").unwrap();
        let mut app = app_at(tmp.path());
        let roots = vec![tmp.path().to_path_buf()];
        app.set_index(IndexHandle::start(
            ferrite_index::crawl::CrawlOptions::new(roots),
            || {},
        ));
        pump_until(&mut app, |a| a.index_status.done);
        (tmp, app)
    }

    #[test]
    fn search_finds_and_reveals() {
        let (tmp, mut app) = indexed_app();
        app.dispatch(Action::Search);
        let search = app.search.as_mut().unwrap();
        search.query = "anrep ext:pdf".into();
        search.refresh(app.index.as_mut().unwrap(), false);
        pump_until(&mut app, |a| {
            a.search.as_ref().is_some_and(|s| s.total == 1)
        });
        let found = app.search.as_ref().unwrap().results[0].path.clone();
        assert_eq!(found, tmp.path().join("alpha").join("annual-report.pdf"));
        app.explorer.reveal(&found);
        app.settle();
        assert_eq!(
            app.explorer.current.dir.as_deref(),
            Some(tmp.path().join("alpha").as_path())
        );
    }

    #[test]
    fn visits_feed_the_jump_list_and_timeline_lists_new_files() {
        let (tmp, mut app) = indexed_app();
        app.sync_shell();
        app.explorer.navigate_to(tmp.path().join("beta"), None);
        app.settle();
        app.sync_shell();
        let ranked = app.frecency.rank("beta", now_secs(), 10);
        assert_eq!(ranked.len(), 1);
        assert!(app.frecency_dirty);

        app.dispatch(Action::Timeline);
        assert!(app.timeline_active);
        pump_until(&mut app, |a| a.timeline.as_ref().is_some_and(|t| t.loaded));
        let files = &app.timeline.as_ref().unwrap().files;
        assert_eq!(files.len(), 2, "readme.md and annual-report.pdf");
        app.dispatch(Action::Cancel);
        assert!(app.timeline.is_none());
    }

    #[test]
    fn cancel_leaves_visual_mode() {
        let tmp = tree();
        let mut app = app_at(tmp.path());
        app.dispatch(Action::ToggleVisual);
        assert!(app.explorer.is_visual());
        app.dispatch(Action::Cancel);
        assert!(!app.explorer.is_visual());
    }

    /// Draws headless frames through every overlay to catch layout panics.
    #[test]
    fn renders_with_overlays_open() {
        let tmp = tree();
        let mut app = app_at(tmp.path());
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1240.0, 740.0))),
            ..Default::default()
        };
        let frame = |app: &mut FerriteApp| {
            let _ = ctx.run_ui(input.clone(), |ui| app.ui(ui));
        };
        frame(&mut app);
        app.dispatch(Action::HintJump);
        assert!(app.hints.is_some(), "visible rows should produce hints");
        frame(&mut app);
        app.dispatch(Action::Cancel);
        app.dispatch(Action::CommandPalette);
        frame(&mut app);
        frame(&mut app);
        app.palette = None;
        app.dispatch(Action::EditPath);
        frame(&mut app);
        frame(&mut app);
        assert!(app.path_edit.is_some());
        app.path_edit = None;
        app.dispatch(Action::BulkRename);
        frame(&mut app);
        assert!(app.rename.is_some());
        app.rename = None;
        app.dispatch(Action::FrecencyJump);
        frame(&mut app);
        frame(&mut app);
        assert!(app.jump.is_some());
    }
}
