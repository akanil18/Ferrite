//! The application controller: owns the explorer and all overlays, routes
//! input by mode, and draws a frame. The `ferrite` binary only wraps this in
//! an `eframe::App`.

mod os_drag;
mod settings_glue;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use egui::{Context, Key, Modifiers, Order, Rect, Ui, UiBuilder, pos2, vec2};
use ferrite_core::format::{format_count, format_size, group_thousands};

use crate::actions::Action;
use crate::checksum_view::{self, ChecksumView};
use crate::chrome::{self, Mode, Shell};
use crate::confirm::{self, Confirm};
use crate::conflict_view::{self, ConflictView};
use crate::context_menu::{self, ContextMenu};
use crate::disk_map;
use crate::drives_view::{self, DrivesView};
use crate::explorer::grouping::{GroupBy, ViewMode};
use crate::explorer::view::{self, ColumnWidths, DropZone};
use crate::explorer::{ColumnRole, ColumnStatus, Explorer, VisibleRow};
use crate::file_ops::{FileOps, Finished, Request};
use crate::finder;
use crate::hints::{self, HintInput};
use crate::inline_rename::{Apply, InlineRename};
use crate::jump_view::{self, JumpView};
use crate::keymap::{Keymap, Preset};
use crate::launcher::{Launcher, Outcome};
use crate::nested_map::NestedMap;
use crate::new_menu::{Choice, NewKinds, NewMenu};
use crate::palette::{self, Outcome as PickerOutcome, Picker};
use crate::path_edit::{self, PathEdit};
use crate::perf::FrameStats;
use crate::prompt::{self, Prompt};
use crate::properties_view::{self, PropertiesView};
use crate::recovery_view::RecoveryView;
use crate::remote_view::{self, RemoteAsk};
use crate::rename_view::{self, RenameSession};
use crate::search_view::{self, IndexStatus, SearchView};
use crate::sidebar::{self, Sidebar};
use crate::sys_clip::{ClipEvent, PasteTarget, SysClip};
use crate::terminal::Terminal;
use crate::theme;
use crate::timeline_view::{Keep, TimelineView};
use crate::toast::Toasts;
use crate::toolbar;
use crate::versions_view::{self, VersionsView};
use crate::workers::{Command, Workers};
use ferrite_core::checksum::Algo;
use ferrite_core::config_watch::{ConfigEvent, ConfigWatcher};
use ferrite_core::dir_watch::DirWatcher;
use ferrite_core::entry::{SortKey, SortOrder};
use ferrite_core::frecency::Frecency;
use ferrite_core::layout::{Axis, Node};
use ferrite_core::opener::Launch;
use ferrite_core::ops::{Op, unique_destination};
use ferrite_core::remote;
use ferrite_core::settings::Settings;
use ferrite_core::tags::Tags;
use ferrite_core::ui_state::UiState;
use ferrite_core::workspace::{TabLayout, Workspace, Workspaces};
use ferrite_index::scan::ScanStatus;
use ferrite_index::service::{IndexHandle, Response};
use ferrite_plugins::{CommandContext, FileRequest, HostEvent, PluginCommand, PluginHost, Reply};

/// Waiting for the letter after `m` or `'`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending {
    SetMark,
    JumpToMark,
    /// `o` was pressed: the next letter picks the sort order.
    Sort,
    /// `t` was pressed: the next letter toggles a tag (x clears).
    Tag,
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

pub type PaneId = u32;

/// Starts an index of these roots, leaving out folders with these names.
type IndexStarter = Box<dyn Fn(Vec<PathBuf>, Vec<String>) -> IndexHandle>;

/// A command palette entry: a built-in action or a plugin command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaletteEntry {
    Action(Action),
    Plugin(String),
}

/// A tab: a tree of panes and the one with focus.
#[derive(Clone, Debug)]
struct Tab {
    root: Node<PaneId>,
    focus: PaneId,
}

impl Tab {
    fn single(pane: PaneId) -> Self {
        Self {
            root: Node::leaf(pane),
            focus: pane,
        }
    }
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
    /// The focused pane of the active tab.
    pub explorer: Explorer,
    /// Every other pane, of every tab.
    panes: BTreeMap<PaneId, Explorer>,
    tabs: Vec<Tab>,
    active_tab: usize,
    next_pane: PaneId,
    /// Each pane's drop zones from the last frame (drag between panes).
    zones: Vec<(PaneId, Vec<DropZone>)>,
    /// The navigation sidebar and its drop targets from the last frame.
    sidebar: Sidebar,
    sidebar_zones: Vec<DropZone>,
    /// Dragging files to and from other apps.
    os_drag: os_drag::OsDrag,
    /// Desktop, Downloads and friends under home, for the sidebar.
    special_folders: Vec<(&'static str, PathBuf)>,
    /// App-level jobs: file operations, path completion, saving state.
    workers: Workers,
    terminal: Option<Terminal>,
    /// Hears Windows asking to remove a drive (Safely Remove, Eject).
    drive_listener: Option<ferrite_core::eject::Listener>,
    /// The "Send to…" picker, while open.
    send_to: Option<crate::send_to::SendTo>,
    /// The Windows share sheet being opened on a thread.
    share_job: Option<crossbeam_channel::Receiver<Result<(), String>>>,
    /// Setting or restoring the default file manager (Windows).
    default_job: Option<crossbeam_channel::Receiver<Result<String, String>>>,
    /// Folders handed over by later launches of Ferrite.
    launches: Option<crossbeam_channel::Receiver<ferrite_core::launch::Request>>,
    /// "Always keep on this device" / "Free up space" running on a thread.
    cloud_job: Option<crossbeam_channel::Receiver<(bool, usize, Vec<String>)>>,
    /// Ejects running on a helper thread: the drive and how it went.
    ejects: Option<crossbeam_channel::Receiver<(PathBuf, Result<(), String>)>>,
    terminal_open: bool,
    /// The next folder change is a pane switch, not a visit.
    skip_visit: bool,
    pub workspaces: Workspaces,
    workspaces_file: Option<PathBuf>,
    prompt: Option<Prompt>,
    remote_ask: RemoteAsk,
    workspace_picker: Option<Picker<usize>>,
    checksum: Option<ChecksumView>,
    settings_view: Option<crate::settings_view::SettingsView>,
    /// Plugin files and whether they are on, for Settings.
    plugin_files: Vec<(String, bool)>,
    /// The `config.toml` in use, and theme.toml's preset and accent row.
    settings: Settings,
    theme_choice: (String, crate::settings_view::Control),
    new_menu: Option<NewMenu>,
    preset_picker: Option<Picker<Preset>>,
    drives: Option<DrivesView>,
    properties: Option<PropertiesView>,
    versions: Option<VersionsView>,
    context_menu: Option<ContextMenu>,
    /// The Windows shell menu, open on its own thread.
    shell_menu:
        Option<crossbeam_channel::Receiver<Result<ferrite_core::shell_menu::Picked, String>>>,
    /// A yes/no question about Recycle Bin items to delete for good.
    confirm: Option<(Confirm, Vec<ferrite_core::bin::Item>)>,
    /// Retry as administrator, and who holds files in use.
    elevate: crate::elevate_view::ElevateFlow,
    /// Ask to empty the Recycle Bin once its listing arrives.
    empty_bin_when_loaded: bool,
    /// The copy/move clash dialog, while `file_ops` has a conflict.
    conflict_view: ConflictView,
    recovery_view: RecoveryView,
    /// Compare panes is on; recomputed when `compared_at` is old.
    compare_panes: bool,
    compared_at: f64,
    /// Where `keys.toml` lives, to save a preset choice.
    pub keys_file: Option<PathBuf>,
    /// Letters typed for type-ahead, and when the last one came.
    type_ahead: (String, f64),
    new_kinds: NewKinds,
    /// A file just created: renamed in place once the listing shows it.
    rename_created: Option<PathBuf>,
    /// Slot being renamed while `prompt` is open.
    renaming_workspace: Option<usize>,
    /// `prompt` holds the largest-files filter.
    filtering_largest: bool,
    /// Folder size snapshots, for the disk map's Changes view.
    space_history: ferrite_core::space_history::SpaceHistory,
    space_history_file: Option<PathBuf>,
    /// Extra cleanup rules from `config.toml`.
    cleanup_settings: ferrite_core::cleanup::CleanupSettings,
    /// What "Extract to…" extracts, while `prompt` asks where.
    extract_to: Option<Vec<PathBuf>>,
    /// CSV waiting for `prompt` to name its file.
    export_csv: Option<String>,
    /// The last workspace deleted in the picker, for Ctrl+Z.
    deleted_workspace: Option<(usize, Workspace)>,
    /// The folder whose sizes were last asked of the index.
    sizes_for: Option<PathBuf>,
    size_bars: bool,
    /// The path bar may start programs (config.toml `[path_bar]`).
    run_commands: bool,
    disk_map_active: bool,
    disk_types: disk_map::Types,
    nested_map: NestedMap,
    /// When git status was last refreshed (app time, seconds).
    git_checked_at: f64,
    plugins: Option<PluginHost>,
    pub plugin_commands: Vec<PluginCommand>,
    /// `[plugins.*]` from config.toml, handed to the plugin host.
    plugin_settings: ferrite_plugins::PluginSettings,
    /// The plugin host has reported its commands at least once.
    plugins_loaded: bool,
    config: Option<ConfigWatcher>,
    /// Follows the folders on screen, so changes made elsewhere show up.
    dir_watch: Option<DirWatcher>,
    /// Opens files in other apps, off the UI thread.
    launcher: Launcher,
    /// Last applied text of each config file (editors save twice).
    config_texts: BTreeMap<String, String>,
    /// The palette changed: egui's visuals must follow next frame.
    visuals_dirty: bool,
    pub frames: FrameStats,
    pub keymap: Keymap,
    pub shell: Shell,
    pub toasts: Toasts,
    home: Option<PathBuf>,
    shown_dir: Option<PathBuf>,
    palette: Option<Picker<PaletteEntry>>,
    path_edit: Option<PathEdit>,
    hints: Option<HintMode>,
    pending: Option<Pending>,
    /// Type-to-filter: typed text goes into the current folder's filter.
    filtering: Option<String>,
    /// F2: renaming the selected item in its row.
    inline_rename: Option<InlineRename>,
    pub file_ops: FileOps,
    pub clipboard: Option<Clipboard>,
    /// The system clipboard (Windows), next to Ferrite's own.
    sys_clip: SysClip,
    /// Text to put on the clipboard at the next frame (Copy as path).
    copy_text: Option<String>,
    rename: Option<RenameSession>,
    index: Option<IndexHandle>,
    index_status: IndexStatus,
    /// Starts an index over the given roots (set by the binary), for
    /// config.toml changes.
    index_starter: Option<IndexStarter>,
    index_roots: Vec<PathBuf>,
    /// Folder names left out of the index.
    index_skip: Vec<String>,
    /// Roots used when config.toml lists none.
    fallback_roots: Vec<PathBuf>,
    /// A new index crawling changed roots; the old one answers until it
    /// is done.
    next_index: Option<IndexHandle>,
    search: Option<SearchView>,
    jump: Option<JumpView>,
    timeline: Option<TimelineView>,
    timeline_active: bool,
    pub frecency: Frecency,
    /// Where frecency is saved, and whether it changed since.
    frecency_file: Option<PathBuf>,
    tags: Arc<Tags>,
    tags_file: Option<PathBuf>,
    frecency_dirty: bool,
    frecency_saved_at: f64,
    /// View settings remembered between runs (`ui.toml`).
    pub ui_state: UiState,
    ui_state_file: Option<PathBuf>,
    ui_state_dirty: bool,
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
            panes: BTreeMap::new(),
            tabs: vec![Tab::single(0)],
            active_tab: 0,
            next_pane: 1,
            zones: Vec::new(),
            sidebar: Sidebar::default(),
            sidebar_zones: Vec::new(),
            os_drag: os_drag::OsDrag::default(),
            special_folders: home
                .as_deref()
                .map(ferrite_core::places::special_folders)
                .unwrap_or_default(),
            terminal: None,
            terminal_open: false,
            skip_visit: false,
            workspaces: Workspaces::default(),
            workspaces_file: None,
            prompt: None,
            remote_ask: RemoteAsk::default(),
            workspace_picker: None,
            checksum: None,
            settings_view: None,
            plugin_files: Vec::new(),
            settings: Settings::default(),
            theme_choice: settings_glue::theme_choice(""),
            new_menu: None,
            conflict_view: ConflictView::default(),
            recovery_view: RecoveryView::default(),
            drives: None,
            properties: None,
            versions: None,
            context_menu: None,
            shell_menu: None,
            extract_to: None,
            cleanup_settings: Default::default(),
            space_history: Default::default(),
            space_history_file: None,
            confirm: None,
            elevate: Default::default(),
            empty_bin_when_loaded: false,
            preset_picker: None,
            compare_panes: false,
            compared_at: f64::NEG_INFINITY,
            keys_file: None,
            type_ahead: (String::new(), 0.0),
            new_kinds: NewKinds::default(),
            rename_created: None,
            filtering_largest: false,
            export_csv: None,
            renaming_workspace: None,
            deleted_workspace: None,
            sizes_for: None,
            size_bars: true,
            run_commands: true,
            disk_map_active: false,
            disk_types: disk_map::Types::default(),
            nested_map: NestedMap::default(),
            git_checked_at: 0.0,
            plugins: None,
            plugin_commands: Vec::new(),
            plugin_settings: Default::default(),
            plugins_loaded: false,
            config: None,
            dir_watch: DirWatcher::start(workers.waker()).ok(),
            // Tests never hold handles on real drives.
            drive_listener: if cfg!(test) {
                None
            } else {
                ferrite_core::eject::Listener::start(workers.waker())
            },
            ejects: None,
            cloud_job: None,
            send_to: None,
            share_job: None,
            default_job: None,
            launches: None,
            launcher: Launcher::new(workers.waker()),
            sys_clip: SysClip::new(workers.waker()),
            config_texts: BTreeMap::new(),
            visuals_dirty: false,
            frames: FrameStats::default(),
            workers: workers.sibling(),
            explorer: Explorer::new(workers, start),
            keymap: Keymap::default(),
            shell: Shell::default(),
            toasts: Toasts::default(),
            home,
            shown_dir: None,
            palette: None,
            path_edit: None,
            hints: None,
            pending: None,
            filtering: None,
            inline_rename: None,
            file_ops: FileOps::default(),
            clipboard: None,
            copy_text: None,
            rename: None,
            index: None,
            index_status: IndexStatus::default(),
            index_starter: None,
            index_roots: Vec::new(),
            index_skip: settings_glue::skip_list(None),
            fallback_roots: Vec::new(),
            next_index: None,
            search: None,
            jump: None,
            timeline: None,
            timeline_active: false,
            frecency: Frecency::default(),
            frecency_file: None,
            tags: Arc::default(),
            tags_file: None,
            frecency_dirty: false,
            frecency_saved_at: 0.0,
            ui_state: UiState::default(),
            ui_state_file: None,
            ui_state_dirty: false,
            queued: Vec::new(),
        }
    }

    /// The `[plugins.*]` settings of the config read so far.
    pub fn plugin_settings(&self) -> &ferrite_plugins::PluginSettings {
        &self.plugin_settings
    }

    /// Connects the search index (started by the binary).
    pub fn set_index(&mut self, index: IndexHandle) {
        self.index = Some(index);
    }

    /// Indexes `roots` with `start`, and again whenever config.toml's
    /// `[index]` settings change (`fallback` when it lists none).
    pub fn set_index_roots(
        &mut self,
        roots: Vec<PathBuf>,
        fallback: Vec<PathBuf>,
        start: impl Fn(Vec<PathBuf>, Vec<String>) -> IndexHandle + 'static,
    ) {
        self.index = Some(start(roots.clone(), self.index_skip.clone()));
        self.index_roots = roots;
        self.fallback_roots = fallback;
        self.index_starter = Some(Box::new(start));
        self.next_index = None;
    }

    /// config.toml changed: re-index when what to index differs.
    fn apply_settings(&mut self, text: &str) -> Vec<String> {
        let settings = match Settings::from_toml(text) {
            Ok(s) => s,
            Err(e) => return vec![e],
        };
        let mut errors = Vec::new();
        let roots = settings.roots_or(&self.fallback_roots);
        self.cleanup_settings = settings.cleanup.clone();
        self.run_commands = settings.path_bar.run_commands;
        crate::i18n::set_language(&settings.ui.language);
        self.plugin_settings = ferrite_plugins::settings_from_config(text);
        if let Some(host) = &self.plugins {
            host.set_settings(self.plugin_settings.clone());
        }
        self.workers.verify_copies = settings.copy.verify;
        if let Some(connector) = remote::connector() {
            connector.configure(&settings.remote);
        }
        if !ferrite_core::logging::set_level(&settings.log.level) {
            errors.push(format!("unknown log level `{}`", settings.log.level));
        }
        if self.settings.preview != settings.preview {
            ferrite_preview::limits::set(&settings.preview);
            for ex in std::iter::once(&mut self.explorer).chain(self.panes.values_mut()) {
                ex.forget_previews();
            }
        }
        let skip = settings_glue::skip_list(settings.index.skip.as_ref());
        let same_skip = skip == self.index_skip;
        self.settings = settings;
        self.index_skip = skip;
        let Some(start) = &self.index_starter else {
            return errors;
        };
        if roots == self.index_roots && same_skip {
            return errors;
        }
        self.next_index = Some(start(roots.clone(), self.index_skip.clone()));
        let names: Vec<String> = roots.iter().map(|r| r.display().to_string()).collect();
        self.toasts.info(format!(
            "Indexing {}: search uses the old index until it finishes",
            names.join(", ")
        ));
        self.index_roots = roots;
        errors
    }

    /// Swaps in the new index once its first crawl is done.
    fn pump_next_index(&mut self) {
        let Some(next) = &self.next_index else { return };
        let mut ready = None;
        while let Some(response) = next.try_recv() {
            if let Response::Progress {
                records,
                done: true,
            } = response
            {
                ready = Some(records);
            }
        }
        let Some(records) = ready else { return };
        self.index = self.next_index.take();
        self.index_status = IndexStatus {
            records,
            done: true,
        };
        self.sizes_for = None;
        if let Some(index) = &mut self.index {
            if let Some(search) = &mut self.search {
                search.refresh(index, true);
            }
            if let Some(timeline) = &mut self.timeline {
                timeline.request(Some(index), today_start());
            }
        }
        self.toasts.info(format!(
            "Index ready: {}",
            format_count(records, "item", "items")
        ));
    }

    /// Uses `frecency` (loaded at startup), saving changes to `file`.
    /// Uses `tags` (loaded at startup), saving changes to `file`.
    pub fn set_tags(&mut self, tags: Tags, file: Option<PathBuf>) {
        self.tags = Arc::new(tags);
        self.tags_file = file;
        self.share_tags();
    }

    fn share_tags(&mut self) {
        if let Some(search) = &mut self.search {
            search.tags = Arc::clone(&self.tags);
        }
        for ex in std::iter::once(&mut self.explorer).chain(self.panes.values_mut()) {
            ex.tags = Arc::clone(&self.tags);
        }
    }

    /// Applies `change` to the tags, then saves and shows the result.
    fn change_tags<R>(&mut self, change: impl FnOnce(&mut Tags) -> R) -> R {
        let out = change(Arc::make_mut(&mut self.tags));
        self.share_tags();
        if let Some(path) = self.tags_file.clone() {
            let bytes = self.tags.to_toml().into_bytes();
            drop(self.workers.submit(Command::WriteFile { path, bytes }));
        }
        out
    }

    /// `t` then a tag's key: toggles that tag on the selection; `x` clears.
    fn tag_selection(&mut self, key: char) {
        let paths = self.explorer.targets();
        if paths.is_empty() {
            return;
        }
        let count = format_count(paths.len(), "item", "items");
        if key == 'x' {
            let n = self.change_tags(|t| t.clear(&paths));
            self.toasts.info(if n == 0 {
                "No tags to clear".to_owned()
            } else {
                format!("Cleared tags on {}", format_count(n, "item", "items"))
            });
            return;
        }
        let Some(style) = theme::tag_styles().into_iter().find(|t| t.key == key) else {
            self.toasts
                .error(format!("No tag on `{key}`: see [tags] in theme.toml"));
            return;
        };
        let added = self.change_tags(|t| t.toggle(&paths, &style.name));
        self.toasts.info(if added {
            format!("Tagged {count} \u{201c}{}\u{201d}", style.name)
        } else {
            format!("Removed \u{201c}{}\u{201d} from {count}", style.name)
        });
    }

    /// Tags follow Ferrite's own moves, renames and copies.
    fn tags_follow(&mut self, ops: &[Op]) {
        if self.tags.is_empty() {
            return;
        }
        let follows = ops
            .iter()
            .any(|op| matches!(op, Op::Move { .. } | Op::Copy { .. }));
        if !follows {
            return;
        }
        self.change_tags(|tags| {
            for op in ops {
                match op {
                    Op::Move { from, to } => tags.moved(from, to),
                    Op::Copy { from, to } => tags.copied(from, to),
                    _ => {}
                }
            }
        });
    }

    /// Uses folder size snapshots saved earlier, saving new ones to `file`.
    pub fn set_space_history(
        &mut self,
        history: ferrite_core::space_history::SpaceHistory,
        file: Option<PathBuf>,
    ) {
        self.space_history = history;
        self.space_history_file = file;
    }

    pub fn set_frecency(&mut self, frecency: Frecency, file: Option<PathBuf>) {
        self.frecency = frecency;
        self.frecency_file = file;
    }

    /// Uses view settings saved by the last run, saving changes to `file`.
    /// Saves `ui.toml` soon (after a change made outside the app).
    pub fn mark_ui_state_changed(&mut self) {
        self.ui_state_dirty = true;
    }

    pub fn set_ui_state(&mut self, state: UiState, file: Option<PathBuf>) {
        self.ui_state = state;
        self.ui_state_file = file;
        self.explorer.widths = ColumnWidths(self.ui_state.columns).clamped();
        crate::sys_icons::set_enabled(!self.ui_state.themed_icons);
        self.apply_list_options();
    }

    /// Sorts every pane by `order` and remembers it.
    pub fn set_sort(&mut self, order: SortOrder) {
        if self.ui_state.sort == order {
            return;
        }
        self.ui_state.sort = order;
        self.ui_state_dirty = true;
        self.apply_list_options();
        self.toasts.info(format!("Sorted by {}", order.label()));
    }

    /// Lists every pane (and new ones) with the remembered options: sort
    /// order and which files are shown.
    fn apply_list_options(&mut self) {
        let options = self.ui_state.list_options();
        let hide_extensions = self.ui_state.hide_extensions;
        let details = self.ui_state.details;
        self.workers.options = options;
        for ex in std::iter::once(&mut self.explorer).chain(self.panes.values_mut()) {
            ex.set_list_options(options);
            ex.hide_extensions = hide_extensions;
            ex.details = details;
        }
    }

    /// Flips one of the view switches in `ui.toml` and applies it.
    fn toggle_view(&mut self, flag: fn(&mut UiState) -> &mut bool, on: &str, off: &str) {
        let value = flag(&mut self.ui_state);
        *value = !*value;
        let now = *value;
        self.ui_state_dirty = true;
        self.apply_list_options();
        self.toasts.info(if now { on } else { off });
    }

    /// Shows the current folder as `view`, grouped by `group`, and
    /// remembers it for the folder (subfolders inherit it).
    fn set_view(&mut self, view: ViewMode, group: GroupBy) {
        self.explorer.set_view(view, group);
        if let Some(dir) = self.explorer.current.dir.clone() {
            let saved = ferrite_core::ui_state::FolderView {
                view: view.id().into(),
                group: group.id().into(),
            };
            self.ui_state.set_view(&dir, saved);
            self.ui_state_dirty = true;
        }
    }

    /// The remembered view of the folder just opened.
    fn apply_folder_view(&mut self) {
        let Some(dir) = self.explorer.current.dir.as_deref() else {
            return;
        };
        let (view, group) = match self.ui_state.view_for(dir) {
            Some(v) => (
                ViewMode::from_id(&v.view).unwrap_or_default(),
                GroupBy::from_id(&v.group).unwrap_or_default(),
            ),
            None => (ViewMode::Columns, GroupBy::None),
        };
        self.explorer.set_view(view, group);
    }

    /// Groups the list (switching to it from the columns view).
    fn group_by(&mut self, group: GroupBy) {
        let view = match self.explorer.view {
            ViewMode::Columns if group != GroupBy::None => ViewMode::List,
            v => v,
        };
        self.set_view(view, group);
        self.toasts.info(format!("Grouped by {}", group.title()));
    }

    fn sort_by(&mut self, key: SortKey) {
        self.set_sort(self.ui_state.sort.choose(key));
    }

    /// Uses saved workspaces (loaded at startup), saving changes to `file`.
    pub fn set_workspaces(&mut self, workspaces: Workspaces, file: Option<PathBuf>) {
        self.workspaces = workspaces;
        self.workspaces_file = file;
    }

    /// Connects the Lua plugin host: its previewers reach every pane's
    /// workers, its commands the palette.
    pub fn set_plugins(&mut self, host: PluginHost) {
        let previewer = host.previewer();
        self.workers.set_plugins(previewer.clone());
        for ex in std::iter::once(&mut self.explorer).chain(self.panes.values_mut()) {
            ex.workers_mut().set_plugins(previewer.clone());
        }
        host.set_settings(self.plugin_settings.clone());
        self.plugins = Some(host);
    }

    /// Hot reload: changes to the config files arrive through `watcher`.
    pub fn set_config_watcher(&mut self, watcher: ConfigWatcher) {
        self.config = Some(watcher);
    }

    /// Applies `theme.toml` or `keys.toml` (at startup and on change).
    /// Problems show as an error toast; the rest of the file still applies.
    pub fn apply_config(&mut self, name: &str, text: &str) {
        if self.config_texts.get(name).is_some_and(|t| t == text) {
            return;
        }
        let errors = match name {
            "theme.toml" => {
                let (palette, mut errors) = theme::Palette::from_toml(text);
                theme::set_palette(palette);
                let (tags, mut more) = theme::tags_from_toml(text);
                theme::set_tag_styles(tags);
                errors.append(&mut more);
                self.visuals_dirty = true;
                self.theme_choice = settings_glue::theme_choice(text);
                errors
            }
            "config.toml" => self.apply_settings(text),
            "keys.toml" => {
                let (keymap, errors) = Keymap::from_toml(text);
                self.keymap = keymap;
                self.warn_unknown_plugin_keys();
                errors
            }
            _ => return,
        };
        let reload = self
            .config_texts
            .insert(name.to_owned(), text.to_owned())
            .is_some();
        match errors.as_slice() {
            [] if reload => self.toasts.info(format!("Reloaded {name}")),
            [] => {}
            [one] => self.toasts.error(format!("{name}: {one}")),
            [first, rest @ ..] => self
                .toasts
                .error(format!("{name}: {first} (and {} more)", rest.len())),
        }
    }

    fn pump_config(&mut self) {
        let events: Vec<ConfigEvent> = match &self.config {
            Some(watcher) => std::iter::from_fn(|| watcher.try_recv()).collect(),
            None => Vec::new(),
        };
        for event in events {
            match event {
                ConfigEvent::File { name, text } => {
                    self.apply_config(&name, text.as_deref().unwrap_or(""));
                }
                ConfigEvent::Plugins => {
                    if let Some(host) = &self.plugins {
                        host.reload();
                    }
                }
            }
        }
        let Some(host) = &self.plugins else { return };
        let events: Vec<HostEvent> = std::iter::from_fn(|| host.try_recv()).collect();
        for event in events {
            match event {
                HostEvent::Loaded(catalog) => {
                    let reload = !self.plugin_commands.is_empty();
                    self.plugin_commands = catalog.commands;
                    self.plugin_files = settings_glue::plugin_files(&catalog.plugins, &catalog.off);
                    self.plugins_loaded = true;
                    self.warn_unknown_plugin_keys();
                    if let Some(first) = catalog.errors.first() {
                        self.toasts.error(format!("Plugin error: {first}"));
                    } else if reload {
                        self.toasts.info(format!(
                            "Reloaded {}",
                            format_count(catalog.plugins.len(), "plugin", "plugins")
                        ));
                    }
                }
                HostEvent::Hung { plugin, what } => self.toasts.error(format!(
                    "Plugin {plugin} stopped answering ({what}): it is off until you save it again"
                )),
                HostEvent::Ran { id, result, files } => {
                    self.toasts.end_progress(&format!("plugin.{id}"));
                    self.plugin_files(files);
                    match result {
                        Ok(Reply::Toast(text)) => self.toasts.info(text),
                        Ok(Reply::Navigate(dir)) => self.explorer.navigate_to(dir, None),
                        Ok(Reply::Nothing) => {}
                        Err(err) => self.toasts.error(format!("Plugin command failed: {err}")),
                    }
                }
                HostEvent::Progress { id, fraction, text } => {
                    let text = match fraction {
                        Some(f) => format!("{text} ({:.0}%)", f * 100.0),
                        None => text,
                    };
                    self.toasts.progress(&format!("plugin.{id}"), text);
                }
            }
        }
    }

    /// keys.toml may name plugin commands that don't exist (yet): a
    /// warning, not an error, as plugins load after the keys.
    fn warn_unknown_plugin_keys(&mut self) {
        if !self.plugins_loaded {
            return;
        }
        let unknown: Vec<String> = self
            .keymap
            .plugin_ids()
            .filter(|id| !self.plugin_commands.iter().any(|c| c.id == *id))
            .map(|id| format!("plugin.{id}"))
            .collect();
        if !unknown.is_empty() {
            self.toasts.warn(format!(
                "keys.toml: no plugin command for {}",
                unknown.join(", ")
            ));
        }
    }

    /// Runs the file operations a plugin command queued, through the same
    /// log as Ferrite's own (so they can be undone).
    fn plugin_files(&mut self, files: Vec<FileRequest>) {
        for request in files {
            let request = match request {
                FileRequest::Copy { sources, dest } => Request::Transfer {
                    sources,
                    dest,
                    copy: true,
                },
                FileRequest::Move { sources, dest } => Request::Transfer {
                    sources,
                    dest,
                    copy: false,
                },
                FileRequest::Trash { paths } => Request::Run {
                    ops: paths.into_iter().map(|path| Op::Trash { path }).collect(),
                    label: None,
                    select: None,
                },
            };
            self.file_ops.request(request);
        }
    }

    /// The selection as (path, is folder), for plugin `when` filters.
    fn plugin_selection(&self) -> Vec<(PathBuf, bool)> {
        let current = &self.explorer.current;
        let dirs: std::collections::HashSet<&str> = current
            .entries
            .iter()
            .filter(|e| e.is_dir())
            .map(|e| e.name.as_str())
            .collect();
        self.explorer
            .targets()
            .into_iter()
            .map(|p| {
                let is_dir = p
                    .file_name()
                    .is_some_and(|n| dirs.contains(n.to_string_lossy().as_ref()));
                (p, is_dir)
            })
            .collect()
    }

    /// Plugin commands that fit the selection: (id, title).
    fn plugin_commands_for_selection(&self, only_filtered: bool) -> Vec<(String, String)> {
        let selection = self.plugin_selection();
        self.plugin_commands
            .iter()
            .filter(|c| !only_filtered || c.when.is_some())
            .filter(|c| c.applies(&selection))
            .map(|c| (c.id.clone(), c.title.clone()))
            .collect()
    }

    fn run_plugin(&mut self, id: &str) {
        let Some(host) = &self.plugins else { return };
        let ctx = CommandContext {
            dir: self.explorer.current.dir.clone().unwrap_or_default(),
            selected: self.explorer.targets(),
        };
        host.run(id, ctx);
    }

    /// Writes state that is saved lazily. Called on exit (blocking is fine).
    pub fn save_now(&mut self) {
        self.collect_ui_state();
        if let (true, Some(file)) = (self.frecency_dirty, &self.frecency_file) {
            if let Err(err) =
                ferrite_core::config::write_atomic(file, self.frecency.to_toml().as_bytes())
            {
                log::warn!("could not save {}: {err}", file.display());
            }
            self.frecency_dirty = false;
        }
        if let (true, Some(file)) = (self.ui_state_dirty, &self.ui_state_file) {
            if let Err(err) =
                ferrite_core::config::write_atomic(file, self.ui_state.to_toml().as_bytes())
            {
                log::warn!("could not save {}: {err}", file.display());
            }
            self.ui_state_dirty = false;
        }
    }

    /// Saves frecency on a worker at most every few seconds.
    fn save_later(&mut self, time: f64) {
        const SAVE_EVERY_SECS: f64 = 5.0;
        self.collect_ui_state();
        if let (true, Some(path)) = (self.ui_state_dirty, self.ui_state_file.clone()) {
            let bytes = self.ui_state.to_toml().into_bytes();
            drop(self.workers.submit(Command::WriteFile { path, bytes }));
            self.ui_state_dirty = false;
        }
        if !self.frecency_dirty || time - self.frecency_saved_at < SAVE_EVERY_SECS {
            return;
        }
        if let Some(path) = self.frecency_file.clone() {
            let bytes = self.frecency.to_toml().into_bytes();
            drop(self.workers.submit(Command::WriteFile { path, bytes }));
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
        let started = Instant::now();
        let ctx = ui.ctx().clone();
        self.pump();
        if std::mem::take(&mut self.visuals_dirty) {
            theme::apply_visuals(&ctx);
        }
        let zoom = self.ui_state.zoom_factor();
        if (ctx.zoom_factor() - zoom).abs() > 1e-3 {
            ctx.set_zoom_factor(zoom);
        }
        for action in std::mem::take(&mut self.queued) {
            self.dispatch(action);
        }
        self.handle_input(&ctx);
        if let Some(text) = self.copy_text.take() {
            ctx.copy_text(text);
        }
        self.sync_shell();

        let layout = chrome::begin(ui, &self.shell);
        if layout.breadcrumb_clicked && self.path_edit.is_none() {
            self.dispatch(Action::EditPath);
        }
        if let Some(i) = layout.tab_detached {
            self.detach_tab(i);
        }
        match layout.tab_clicked {
            Some(i) if i < self.tabs.len() => {
                self.timeline_active = false;
                self.switch_tab(i);
            }
            Some(_) => self.timeline_active = self.timeline.is_some(),
            None => {}
        }
        self.path_bar(ui, layout.path_bar);
        self.toolbar_ui(ui, &layout);

        let main = self.sidebar_ui(ui, layout.body);
        let (panes_rect, terminal_rect) = self.split_body(main);
        let mut body = ui.new_child(UiBuilder::new().max_rect(main));
        body.set_clip_rect(main);
        if let (true, Some(timeline)) = (self.timeline_active, &mut self.timeline) {
            if let Some(path) = timeline.ui(&mut body, panes_rect, self.home.as_deref()) {
                self.timeline_active = false;
                self.explorer.reveal(&path);
            }
        } else if self.disk_map_active {
            let index_on = self.index.is_some();
            let types = &mut self.disk_types;
            let now = now_secs();
            let baseline = disk_map::Baseline {
                snapshot: self
                    .explorer
                    .current
                    .dir
                    .as_deref()
                    .and_then(|d| self.space_history.baseline(d, now)),
                now,
            };
            let ex = &self.explorer;
            let nested = &mut self.nested_map;
            match disk_map::show(
                &mut body, panes_rect, ex, index_on, types, nested, &baseline,
            ) {
                disk_map::Outcome::None => {}
                disk_map::Outcome::Open(dir) => self.explorer.navigate_to(dir, None),
                disk_map::Outcome::Reveal(path) => {
                    self.disk_map_active = false;
                    self.explorer.reveal(&path);
                }
            }
        } else {
            let active = self.draw_panes(&mut body, panes_rect);
            if let Some(key) = self.explorer.header_sort.take() {
                self.sort_by(key);
            }
            self.rename_ui(&mut body, active);
            self.inline_rename_ui(&mut body);
        }
        if let (Some(rect), Some(term)) = (terminal_rect, &mut self.terminal) {
            let mut area = body.new_child(UiBuilder::new().max_rect(rect));
            term.ui(&mut area, rect);
        }
        self.os_drag_ui(&ctx);
        self.paint_hints(&ctx);
        chrome::end(ui, &layout);

        self.palette_ui(&ctx, ui.max_rect());
        self.search_ui(&ctx, ui.max_rect());
        self.jump_ui(&ctx, ui.max_rect());
        self.workspace_ui(&ctx, ui.max_rect());
        self.checksum_ui(&ctx, ui.max_rect());
        self.settings_ui(&ctx, ui.max_rect());
        self.new_menu_ui(&ctx, ui.max_rect());
        self.preset_ui(&ctx, ui.max_rect());
        self.conflict_ui(&ctx, ui.max_rect());
        self.recovery_ui(&ctx, ui.max_rect());
        self.drives_ui(&ctx, ui.max_rect());
        self.send_to_ui(&ctx, ui.max_rect());
        self.properties_ui(&ctx, ui.max_rect());
        self.versions_ui(&ctx, ui.max_rect());
        self.context_menu_ui(&ctx, ui.max_rect());
        self.confirm_ui(&ctx, ui.max_rect());
        self.remote_ui(&ctx, ui.max_rect());
        self.elevate.ui(&ctx, ui.max_rect(), self.workers.waker());
        self.save_later(ctx.input(|i| i.time));
        self.refresh_git_every(ctx.input(|i| i.time));
        self.update_compare(ctx.input(|i| i.time));
        if let Some(folder) = self.toasts.show(&ctx, layout.body) {
            self.timeline_active = false;
            self.explorer.navigate_to(folder, None);
        }
        if self.terminal.as_ref().is_some_and(|t| t.more_output) {
            ctx.request_repaint();
        }
        self.frames.record(started.elapsed());
        self.frames.overlay(&ctx, layout.body);
    }

    /// Applies worker results and starts queued file operations.
    fn pump(&mut self) {
        let mut events = self.explorer.poll();
        for pane in self.panes.values_mut() {
            events.extend(pane.poll());
        }
        while let Some(event) = self.workers.try_recv() {
            events.push(event);
        }
        for event in events {
            let event = match self.file_ops.handle(event) {
                Ok(done) => {
                    if let Some(done) = done {
                        self.finished(done, true);
                    }
                    continue;
                }
                Err(event) => event,
            };
            if let Some(edit) = &mut self.path_edit {
                let _ = edit.handle(event);
            }
        }
        let drops = std::iter::once(&mut self.explorer)
            .chain(self.panes.values_mut())
            .filter_map(Explorer::take_drop)
            .collect::<Vec<_>>();
        for drop in drops {
            self.file_ops.request(Request::Transfer {
                sources: drop.paths,
                dest: drop.dest,
                copy: drop.copy,
            });
        }
        if let Some(done) = self.file_ops.pump(&mut self.workers) {
            self.finished(done, false);
        }
        self.pump_index();
        self.rename_when_created();
        self.pump_terminal();
        self.pump_config();
        self.pump_dir_watch();
        self.pump_launches();
        self.pump_clipboard();
        self.pump_bin();
        self.pump_drives();
        self.pump_elevate();
        self.pump_cloud();
        let typing = self.rename.is_some() || self.inline_rename.is_some();
        let may_open = !typing && !self.popup_open();
        self.remote_ask.pump(may_open);
    }

    /// A server's question about a password or its key; the folders that
    /// needed the answer load again with it.
    fn remote_ui(&mut self, ctx: &Context, screen: Rect) {
        if self.remote_ask.ui(ctx, screen) == Some(remote_view::Outcome::Answered) {
            for ex in std::iter::once(&mut self.explorer).chain(self.panes.values_mut()) {
                if ex.is_remote() {
                    ex.refresh(None);
                }
            }
        }
    }

    /// Results of running a batch as administrator.
    fn pump_elevate(&mut self) {
        match self.elevate.pump() {
            Some(crate::elevate_view::Event::Done {
                ops,
                result: Ok(()),
            }) => {
                let label = ferrite_core::ops::describe_batch(&ops);
                self.file_ops.log.record(ferrite_core::undo::Batch {
                    label: label.clone(),
                    ops: ops.clone(),
                });
                let done = Finished {
                    message: Ok(format!("{label} (as administrator)")),
                    select: None,
                    done: ops,
                    failed: Vec::new(),
                };
                self.finished(done, true);
            }
            Some(crate::elevate_view::Event::Done { result: Err(e), .. }) => {
                self.toasts.error(format!("As administrator: {e}"));
            }
            Some(crate::elevate_view::Event::Holders(text)) => self.toasts.error(text),
            None => {}
        }
    }

    /// Pins (`keep`) or frees up the selected cloud files on a thread.
    fn set_cloud_pinned(&mut self, keep: bool) {
        let paths = self.explorer.targets();
        if paths.is_empty() || self.cloud_job.is_some() {
            return;
        }
        let (tx, rx) = crossbeam_channel::bounded(1);
        let waker = self.workers.waker();
        let spawned = std::thread::Builder::new()
            .name("ferrite-cloud".into())
            .spawn(move || {
                let mut errors = Vec::new();
                for path in &paths {
                    if let Err(e) = ferrite_core::cloud::set_pinned(path, keep) {
                        let name = path.file_name().unwrap_or(path.as_os_str());
                        errors.push(format!("{}: {e}", name.to_string_lossy()));
                    }
                }
                let _ = tx.send((keep, paths.len(), errors));
                waker();
            });
        if spawned.is_ok() {
            self.cloud_job = Some(rx);
        }
    }

    /// Opens what a launch asked for (`ferrite <folder>`, `/select,<file>`),
    /// in a new tab when `new_tab`.
    pub fn open_request(&mut self, request: ferrite_core::launch::Request, new_tab: bool) {
        if new_tab {
            self.new_tab();
        }
        match (request.dir, request.select) {
            (_, Some(item)) => self.explorer.reveal(&item),
            (Some(dir), None) => self.explorer.navigate_to(dir, None),
            (None, None) => {}
        }
    }

    /// Later launches of Ferrite send their folders here.
    pub fn set_launch_requests(
        &mut self,
        requests: crossbeam_channel::Receiver<ferrite_core::launch::Request>,
    ) {
        self.launches = Some(requests);
    }

    /// Makes Ferrite (or File Explorer again) the default file manager.
    /// Registry writes under HKCU, on a thread.
    fn set_default_manager(&mut self, ferrite: bool) {
        if !cfg!(windows) || self.default_job.is_some() {
            return;
        }
        let (tx, rx) = crossbeam_channel::bounded(1);
        let waker = self.workers.waker();
        let spawned = std::thread::Builder::new()
            .name("ferrite-default".into())
            .spawn(move || {
                let result = if cfg!(test) {
                    Err("not in tests".to_owned())
                } else {
                    default_manager(ferrite)
                };
                let _ = tx.send(result);
                waker();
            });
        if spawned.is_ok() {
            self.default_job = Some(rx);
        }
    }

    /// Share: the Windows share sheet; elsewhere the paths are copied.
    fn share(&mut self) {
        let paths = self.explorer.targets();
        if paths.is_empty() || self.share_job.is_some() {
            return;
        }
        if !ferrite_core::shell_menu::SUPPORTED {
            self.dispatch(Action::CopyPath);
            return;
        }
        let (tx, rx) = crossbeam_channel::bounded(1);
        let waker = self.workers.waker();
        let spawned = std::thread::Builder::new()
            .name("ferrite-share".into())
            .spawn(move || {
                let verb = ferrite_core::shell_menu::SHARE_VERB;
                let result = if cfg!(test) {
                    Err("not in tests".to_owned())
                } else {
                    ferrite_core::shell_menu::invoke_verb(&paths, verb)
                };
                let _ = tx.send(result);
                waker();
            });
        if spawned.is_ok() {
            self.share_job = Some(rx);
        }
    }

    fn send_to_ui(&mut self, ctx: &Context, screen: Rect) {
        let Some(picker) = &mut self.send_to else {
            return;
        };
        match picker.ui(ctx, screen, self.home.as_deref()) {
            crate::send_to::Picked::Open => {}
            crate::send_to::Picked::Close => self.send_to = None,
            crate::send_to::Picked::Send(target) => {
                self.send_to = None;
                self.send(target);
            }
        }
    }

    /// Sends the selection: shortcuts on the desktop, copies, or a zip.
    /// All of them are undoable file operations.
    fn send(&mut self, target: crate::send_to::Target) {
        use crate::send_to::Target;
        let sources = self.explorer.targets();
        if sources.is_empty() {
            return;
        }
        match target {
            Target::Zip => self.compress(),
            Target::CopyTo(dest) => self.file_ops.request(Request::Transfer {
                sources,
                dest,
                copy: true,
            }),
            Target::DesktopShortcut => {
                let Some(home) = self.home.clone() else {
                    return;
                };
                let desktop = crate::send_to::desktop(&home);
                let ops = sources
                    .into_iter()
                    .map(|target| Op::Link {
                        path: desktop.join(ferrite_core::ops::link_name(&target)),
                        target,
                    })
                    .collect();
                self.file_ops.request(Request::Run {
                    ops,
                    label: None,
                    select: None,
                });
            }
        }
    }

    fn pump_cloud(&mut self) {
        while let Some(request) = self.launches.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.open_request(request, true);
        }
        if let Some(result) = self.default_job.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.default_job = None;
            match result {
                Ok(done) => self.toasts.info(done),
                Err(e) => self
                    .toasts
                    .error(format!("Couldn't change the default: {e}")),
            }
        }
        if let Some(result) = self.share_job.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.share_job = None;
            if let Err(e) = result {
                self.toasts.error(format!("Couldn't share: {e}"));
            }
        }
        let Some((keep, n, errors)) = self.cloud_job.as_ref().and_then(|rx| rx.try_recv().ok())
        else {
            return;
        };
        self.cloud_job = None;
        match errors.first() {
            Some(first) => self.toasts.error(format!("Couldn't change {first}")),
            None if keep => self.toasts.info(format!(
                "Keeping {} on this device",
                format_count(n, "item", "items")
            )),
            None => self.toasts.info(format!(
                "Freeing up space for {}",
                format_count(n, "item", "items")
            )),
        }
        self.explorer.refresh(None);
    }

    /// Lets go of drives Windows wants to remove, and reports ejects.
    fn pump_drives(&mut self) {
        while let Some(event) = self.drive_listener.as_ref().and_then(|l| l.try_recv()) {
            match event {
                ferrite_core::eject::DriveEvent::Leaving(leaving) => {
                    self.release_drive(&leaving.root);
                    let _ = leaving.done.send(());
                }
                ferrite_core::eject::DriveEvent::Arrived(root) => {
                    let text = format!("Drive {} connected · click to open", root.display());
                    self.toasts.link(text, root);
                }
            }
        }
        let Some((root, result)) = self.ejects.as_ref().and_then(|rx| rx.try_recv().ok()) else {
            return;
        };
        self.ejects = None;
        let name = root.display().to_string();
        match result {
            Ok(()) => self.toasts.info(format!("{name} can be removed safely")),
            Err(why) => self.toasts.error(format!("{name}: {why}")),
        }
    }

    /// Moves everything off `root` so Windows can eject it: panes there go
    /// home, the terminal leaves, and watchers and size walks stop.
    fn release_drive(&mut self, root: &Path) {
        let home = self.home.clone().unwrap_or_else(|| PathBuf::from("/"));
        if home.starts_with(root) {
            return;
        }
        let explorers = std::iter::once(&mut self.explorer).chain(self.panes.values_mut());
        for ex in explorers {
            if ex
                .current
                .dir
                .as_deref()
                .is_some_and(|d| d.starts_with(root))
            {
                ex.navigate_to(home.clone(), None);
            }
        }
        if let Some(term) = &mut self.terminal
            && term.cwd.as_deref().is_none_or(|d| d.starts_with(root))
        {
            term.follow(&home);
        }
        if let Some(index) = &mut self.index {
            index.release(root);
        }
        self.sizes_for = None;
        self.pump_dir_watch();
    }

    /// Ejects the drive at `root` on a helper thread, after letting go of it.
    fn eject(&mut self, root: PathBuf) {
        if self.ejects.is_some() {
            return;
        }
        self.release_drive(&root);
        let (tx, rx) = crossbeam_channel::bounded(1);
        let waker = self.workers.waker();
        let spawned = std::thread::Builder::new()
            .name("ferrite-eject-drive".into())
            .spawn(move || {
                // Give watchers and the shell a moment to let go.
                std::thread::sleep(std::time::Duration::from_millis(400));
                let result = if cfg!(test) {
                    Err("not in tests".to_owned())
                } else {
                    ferrite_core::eject::eject(&root)
                };
                let _ = tx.send((root, result));
                waker();
            });
        if spawned.is_ok() {
            self.ejects = Some(rx);
            self.toasts.info("Ejecting…");
        }
    }

    /// Opens files the explorers asked to open, and reports launches.
    fn pump_launches(&mut self) {
        let opened: Vec<PathBuf> = std::iter::once(&mut self.explorer)
            .chain(self.panes.values_mut())
            .flat_map(Explorer::take_open_files)
            .collect();
        if !opened.is_empty() {
            if opened.iter().any(|p| remote::is_remote(p)) {
                self.toasts
                    .info("Opening a read-only copy: changes don't go back to the server");
            }
            self.launch(Launch::Open, opened);
        }
        while let Some(outcome) = self.launcher.try_recv() {
            match outcome {
                Outcome::Folder(dir) => self.explorer.navigate_to(dir, None),
                Outcome::Failed { path, error } => {
                    let name = path.file_name().unwrap_or(path.as_os_str());
                    self.toasts.error(format!(
                        "Could not open {}: {error}",
                        name.to_string_lossy()
                    ));
                }
            }
        }
    }

    /// Results of system clipboard work.
    fn pump_clipboard(&mut self) {
        while let Some(event) = self.sys_clip.try_recv() {
            match event {
                ClipEvent::Wrote(seq) => self.sys_clip.ours = Some(seq),
                ClipEvent::Paste { paths, cut, dest } => {
                    // A cut from elsewhere moves once; the clipboard is ours now.
                    self.sys_clip.ours = Some(ferrite_core::sys_clipboard::sequence());
                    self.file_ops.request(Request::Transfer {
                        sources: paths,
                        dest,
                        copy: !cut,
                    });
                }
                ClipEvent::Created(path) => {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
                    self.toasts
                        .info(format!("Pasted as {}", name.clone().unwrap_or_default()));
                    if path.parent() == self.explorer.current.dir.as_deref() {
                        self.explorer.refresh(name);
                    }
                }
                ClipEvent::Empty => self.toasts.error("Nothing to paste"),
                ClipEvent::Failed(message) => self.toasts.error(message),
            }
        }
    }

    /// Hands `paths` to the system, saying so when some were left out.
    fn launch(&mut self, how: Launch, paths: Vec<PathBuf>) {
        let total = paths.len();
        let skipped = self.launcher.launch(how, paths);
        if skipped > 0 {
            self.toasts.error(format!(
                "Opened the first {} of {total} files; select fewer to open the rest",
                total - skipped
            ));
        }
    }

    /// Files among the targets (Open with and Run as administrator don't
    /// apply to folders).
    fn target_files(&mut self) -> Vec<PathBuf> {
        let files = self.explorer.target_files();
        if files.is_empty() {
            self.toasts.error("Select a file first");
        }
        files
    }

    /// Reloads folders other programs changed, and keeps the watch list in
    /// step with what every pane shows.
    fn pump_dir_watch(&mut self) {
        let Some(watch) = &mut self.dir_watch else {
            return;
        };
        let changed = watch.changed();
        let explorers = std::iter::once(&mut self.explorer).chain(self.panes.values_mut());
        let mut reloaded = false;
        let mut shown = std::collections::BTreeSet::new();
        for ex in explorers {
            if !changed.is_empty() {
                reloaded |= ex.dirs_changed(&changed);
            }
            shown.extend(ex.shown_dirs().filter(|d| !remote::is_remote(d)).cloned());
        }
        watch.set_dirs(shown);
        if reloaded {
            // Sizes and git status may have moved with the files.
            self.sizes_for = None;
        }
    }

    /// Two-way folder sync: the shell's `cd` moves the explorer, and the
    /// explorer's moves are sent to the shell.
    fn pump_terminal(&mut self) {
        let Some(term) = &mut self.terminal else {
            return;
        };
        if let Some(dir) = term.pump()
            && self.explorer.current.dir.as_ref() != Some(&dir)
        {
            self.explorer.navigate_to(dir, None);
        }
        if term.exited {
            self.terminal = None;
            self.terminal_open = false;
            self.toasts.info("The terminal's shell exited");
        } else if let Some(dir) = &self.explorer.current.dir
            && !self.explorer.is_remote()
        {
            term.follow(dir);
        }
    }

    fn pump_index(&mut self) {
        self.pump_next_index();
        let Some(index) = &mut self.index else { return };
        if let Some(dir) = &self.explorer.current.dir
            && self.sizes_for.as_ref() != Some(dir)
            && !self.explorer.is_remote()
        {
            index.sizes(dir);
            self.sizes_for = Some(dir.clone());
        }
        if self.disk_map_active
            && let Some(dir) = &self.explorer.current.dir
        {
            self.disk_types.refresh(index, dir);
            self.nested_map.refresh(index, &self.explorer);
        } else if self.nested_map.is_open() {
            // Closed: stop reading and free the tree.
            index.cancel_tree();
            index.cancel_scan();
            self.nested_map = NestedMap::default();
        }
        while let Some(response) = index.try_recv() {
            match response {
                Response::Progress { records, done } => {
                    self.index_status = IndexStatus { records, done };
                    // Re-run what is on screen so it reflects the new data.
                    if let Some(search) = &mut self.search {
                        search.refresh(index, true);
                    }
                    if let (Some(timeline), true) = (&mut self.timeline, done) {
                        timeline.request(Some(index), today_start());
                    }
                    if done {
                        // Files changed (or the crawl finished): sizes are stale.
                        self.sizes_for = None;
                        self.disk_types.stale = true;
                        self.nested_map.index_changed();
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
                Response::Types {
                    id,
                    dir,
                    types,
                    covered,
                } => self.disk_types.receive(id, dir, types, covered),
                Response::Scan(status) => {
                    let done = |s: &Option<ScanStatus>| s.as_ref().is_some_and(|s| s.done);
                    if done(&status) || status.is_none() {
                        // New totals, or none: what is shown is out of date.
                        self.disk_types.stale = true;
                        self.nested_map.index_changed();
                    }
                    if status.is_none() {
                        self.sizes_for = None;
                    }
                    let problem = |s: &Option<ScanStatus>| s.as_ref()?.problem.clone();
                    if let Some(why) = problem(&status)
                        && problem(&self.disk_types.scan).is_none()
                    {
                        self.toasts
                            .info(format!("Scanning folder by folder: {why}"));
                    }
                    self.disk_types.scan = status;
                }
                Response::Tree {
                    id,
                    tree,
                    elapsed,
                    walked,
                    ..
                } => self.nested_map.receive(id, tree, elapsed, walked),
                Response::Largest {
                    id, files, walked, ..
                } => {
                    if let Some(timeline) = &mut self.timeline {
                        timeline.receive_largest(id, files, walked);
                    }
                }
                Response::Sizes { sizes, .. } => {
                    // Snapshot complete sizes shown in the disk map (at
                    // most daily per folder), saved on a worker.
                    if self.disk_map_active
                        && sizes.complete
                        && self.explorer.current.dir.as_ref() == Some(&sizes.dir)
                        && self
                            .space_history
                            .record(&sizes.dir, &sizes.children, now_secs())
                        && let Some(path) = self.space_history_file.clone()
                    {
                        let bytes = self.space_history.to_toml().into_bytes();
                        drop(self.workers.submit(Command::WriteFile { path, bytes }));
                    }
                    let sizes = Arc::new(sizes);
                    for ex in std::iter::once(&mut self.explorer).chain(self.panes.values_mut()) {
                        if ex.current.dir.as_ref() == Some(&sizes.dir) {
                            ex.set_sizes(Arc::clone(&sizes));
                        }
                    }
                }
            }
        }
    }

    fn finished(&mut self, done: Finished, changed: bool) {
        self.tags_follow(&done.done);
        match done.message {
            Ok(text) => self.toasts.info(text),
            Err(text) => {
                self.rename_created = None;
                let remote = done
                    .failed
                    .iter()
                    .flat_map(ferrite_core::elevate::paths_of)
                    .any(|p| remote::is_remote(&p));
                if !remote {
                    self.elevate
                        .failed(&text, done.failed, self.workers.waker());
                }
                self.toasts.error(text);
            }
        }
        if changed {
            self.explorer.exit_visual();
            self.explorer.refresh(done.select);
            for pane in self.panes.values_mut() {
                pane.refresh(None);
            }
            self.sizes_for = None;
        }
    }

    // -- Input ---------------------------------------------------------------

    /// A popup is open that reads its own keys while drawing.
    fn popup_open(&self) -> bool {
        self.palette.is_some()
            || self.path_edit.is_some()
            || self.search.is_some()
            || self.jump.is_some()
            || self.prompt.is_some()
            || self.workspace_picker.is_some()
            || self.checksum.is_some()
            || self.settings_view.is_some()
            || self.new_menu.is_some()
            || self.preset_picker.is_some()
            || self.file_ops.conflict().is_some()
            || self.file_ops.interrupted().is_some()
            || self.drives.is_some()
            || self.send_to.is_some()
            || self.properties.is_some()
            || self.versions.is_some()
            || self.context_menu.is_some()
            || self.confirm.is_some()
            || self.elevate.is_open()
            || self.remote_ask.is_open()
    }

    fn handle_input(&mut self, ctx: &Context) {
        if self.popup_open() {
            return;
        }
        // The mouse's back and forward buttons, as in a browser.
        let (back, forward) = ctx.input(|i| {
            (
                i.pointer.button_pressed(egui::PointerButton::Extra1),
                i.pointer.button_pressed(egui::PointerButton::Extra2),
            )
        });
        if back {
            self.dispatch(Action::Back);
        }
        if forward {
            self.dispatch(Action::Forward);
        }
        if let (true, Some(term)) = (self.terminal_open, &mut self.terminal)
            && term.focused
        {
            // The shell gets every key but the terminal toggle.
            let keep: Vec<(Key, Modifiers)> = self
                .keymap
                .bindings()
                .iter()
                .filter(|b| b.action == Action::ToggleTerminal)
                .map(|b| (b.chord.key, b.chord.modifiers))
                .collect();
            term.handle_input(ctx, &keep);
            for action in ctx.input_mut(|i| self.keymap.take_actions(i)) {
                self.dispatch(action);
            }
            return;
        }
        if let Some(session) = &mut self.rename {
            let outcome = session.handle_input(ctx);
            self.rename_outcome(outcome);
            return;
        }
        if self.inline_rename.is_some() {
            self.inline_rename_input(ctx);
            return;
        }
        if self.hints.is_some() {
            self.hint_input(ctx);
            return;
        }
        if self.filtering.is_some() {
            self.filter_input(ctx);
            return;
        }
        if let Some(pending) = self.pending {
            self.pending_input(ctx, pending);
            return;
        }
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let commands = ctx.input_mut(|i| self.keymap.take_plugin_commands(i));
        for id in &commands {
            self.run_plugin(id);
        }
        if self.explorer.view == ViewMode::Grid && !self.timeline_active {
            let letters = !self.keymap.type_ahead();
            for action in ctx.input_mut(|i| grid_arrows(i, letters)) {
                self.dispatch(action);
            }
        }
        let actions = ctx.input_mut(|i| self.keymap.take_actions(i));
        if self.keymap.type_ahead() {
            self.type_ahead_input(ctx);
        }
        if !actions.is_empty() || !commands.is_empty() {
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
            Action::TrashGroup if timeline.is_cleanup() => {
                let paths = timeline.group_paths();
                for path in &paths {
                    timeline.remove(path);
                }
                let label = format!(
                    "Moved {} to the trash",
                    format_count(paths.len(), "item", "items")
                );
                self.file_ops.request(Request::Run {
                    ops: paths.into_iter().map(|path| Op::Trash { path }).collect(),
                    label: Some(label),
                    select: None,
                });
            }
            Action::Open if timeline.is_bin() => {
                if let Some(item) = timeline.selected_bin_item() {
                    timeline.run_bin(vec![item], true);
                }
            }
            Action::Open => {
                if let Some(path) = timeline.selected_path() {
                    self.timeline_active = false;
                    self.explorer.reveal(&path);
                }
            }
            Action::Trash if timeline.is_bin() => {
                let item = timeline.selected_bin_item();
                self.confirm_purge(item.into_iter().collect());
            }
            Action::EmptyRecycleBin if timeline.is_bin() => {
                let all = timeline.bin_items().to_vec();
                self.confirm_purge(all);
            }
            Action::Trash if timeline.query().is_some() || !timeline.needs_index() => {
                if let Some(path) = timeline.selected_path() {
                    timeline.remove(&path);
                    self.file_ops.request(Request::Run {
                        ops: vec![Op::Trash { path }],
                        label: None,
                        select: None,
                    });
                }
            }
            Action::KeepThisCopy | Action::KeepOldestCopies | Action::KeepNewestCopies
                if !timeline.needs_index() =>
            {
                let keep = match action {
                    Action::KeepOldestCopies => Some(Keep::Oldest),
                    Action::KeepNewestCopies => Some(Keep::Newest),
                    _ => None,
                };
                let paths = timeline.extra_copies(keep);
                for path in &paths {
                    timeline.remove(path);
                }
                let label = format!(
                    "Moved {} to the trash",
                    format_count(paths.len(), "duplicate", "duplicates")
                );
                self.file_ops.request(Request::Run {
                    ops: paths.into_iter().map(|path| Op::Trash { path }).collect(),
                    label: Some(label),
                    select: None,
                });
            }
            Action::Filter | Action::Search if timeline.query().is_some() => {
                let text = timeline.query().unwrap_or_default().to_owned();
                self.renaming_workspace = None;
                self.filtering_largest = true;
                self.prompt = Some(Prompt::new(
                    "Filter the largest files…",
                    text,
                    "Name text and chips: ext:mp4 size:>100mb modified:<30d tag:review".to_owned(),
                ));
            }
            Action::Timeline
            | Action::LargestFiles
            | Action::FindDuplicates
            | Action::RecycleBin
            | Action::CleanUp => {
                let view = match action {
                    Action::Timeline => "Timeline",
                    Action::LargestFiles => "Largest files",
                    Action::RecycleBin => "Recycle Bin",
                    Action::CleanUp => "Clean up",
                    _ => "Duplicates",
                };
                if view != timeline.title() {
                    return false; // opens that view instead
                }
                self.close_timeline();
            }
            Action::Cancel | Action::Parent => self.close_timeline(),
            _ => return false,
        }
        true
    }

    fn open_timeline(&mut self) {
        self.open_list(TimelineView::default());
    }

    /// The largest files under the current folder.
    fn open_largest(&mut self) {
        let Some(dir) = self.explorer.current.dir.clone() else {
            return;
        };
        self.open_list(TimelineView::largest(dir));
    }

    /// Groups of identical files under the current folder.
    fn open_duplicates(&mut self) {
        let Some(dir) = self.explorer.current.dir.clone() else {
            return;
        };
        self.open_list(TimelineView::duplicates(dir));
    }

    fn open_list(&mut self, view: TimelineView) {
        if !view.needs_index() {
            let timeline = match &mut self.timeline {
                Some(t) if t.mode == view.mode => t,
                slot => slot.insert(view),
            };
            timeline.request(None, today_start());
            self.timeline_active = true;
            return;
        }
        let Some(index) = &mut self.index else {
            self.toasts.error(format!(
                "The {} view needs the file index, which is off",
                view.title().to_lowercase()
            ));
            return;
        };
        let timeline = match &mut self.timeline {
            Some(t) if t.mode == view.mode => t,
            slot => slot.insert(view),
        };
        timeline.request(Some(index), today_start());
        self.timeline_active = true;
    }

    /// Asks where to save the sizes of what is on screen: the largest-files
    /// list when it is shown, else the current folder.
    fn export_sizes(&mut self) {
        let Some(dir) = self.explorer.current.dir.clone() else {
            return;
        };
        let header = [
            "path",
            "name",
            "type",
            "size",
            "modified (UTC)",
            "extension",
        ];
        let ext = |name: &str| {
            Path::new(name)
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .unwrap_or_default()
        };
        let largest = self
            .timeline
            .as_ref()
            .filter(|t| self.timeline_active && t.query().is_some());
        let (rows, what): (Vec<Vec<String>>, String) = match largest {
            Some(t) => (
                t.files
                    .iter()
                    .map(|f| {
                        vec![
                            f.path.to_string_lossy().into_owned(),
                            f.name.clone(),
                            "file".to_owned(),
                            f.size.to_string(),
                            ferrite_core::csv::utc_time(f.modified),
                            ext(&f.name),
                        ]
                    })
                    .collect(),
                "largest files".to_owned(),
            ),
            None => {
                let sizes = self.explorer.sizes.clone();
                let rows = self
                    .explorer
                    .current
                    .entries
                    .iter()
                    .map(|e| {
                        let size = if e.is_dir() {
                            sizes
                                .as_ref()
                                .filter(|s| s.dir == dir)
                                .and_then(|s| s.get(&e.name))
                        } else {
                            Some(e.size)
                        };
                        let modified = e
                            .modified
                            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                            .map_or(0, |d| d.as_secs() as i64);
                        vec![
                            dir.join(&e.name).to_string_lossy().into_owned(),
                            e.name.clone(),
                            if e.is_dir() { "folder" } else { "file" }.to_owned(),
                            size.map(|s| s.to_string()).unwrap_or_default(),
                            ferrite_core::csv::utc_time(modified),
                            if e.is_dir() {
                                String::new()
                            } else {
                                ext(&e.name)
                            },
                        ]
                    })
                    .collect();
                (rows, "sizes".to_owned())
            }
        };
        let base = dir
            .file_name()
            .map_or_else(|| "drive".to_owned(), |n| n.to_string_lossy().into_owned());
        let Some(path) = self.free_path(&format!("{base} {what}.csv")) else {
            return;
        };
        let count = format_count(rows.len(), "row", "rows");
        self.export_csv = Some(ferrite_core::csv::document(&header, &rows));
        self.renaming_workspace = None;
        self.filtering_largest = false;
        self.prompt = Some(Prompt::new(
            "Save the CSV as…",
            path.to_string_lossy().into_owned(),
            format!("{count} · a name alone saves in this folder · Ctrl+Z removes the file"),
        ));
    }

    /// Writes the exported CSV to `name` (relative to the current folder)
    /// as an undoable file operation.
    fn write_csv(&mut self, name: &str, text: String) {
        let path = PathBuf::from(name.trim());
        let path = match &self.explorer.current.dir {
            Some(dir) if path.is_relative() => dir.join(path),
            _ => path,
        };
        self.file_ops.request(Request::Run {
            ops: vec![Op::CreateFile {
                path,
                template: None,
                data: text.into_bytes(),
            }],
            label: None,
            select: None,
        });
    }

    /// Applies the largest-files filter typed in the prompt.
    fn filter_largest(&mut self, text: &str) {
        if let (Some(timeline), Some(index)) = (&mut self.timeline, &mut self.index) {
            timeline.set_query(text);
            timeline.request(Some(index), today_start());
        }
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
        if !action.available() {
            return;
        }
        if self.explorer.is_remote() && !action.works_remotely() {
            self.toasts.error(format!(
                "{}: not possible on a server. Copy the files to this computer first",
                action.title().trim_end_matches('…')
            ));
            return;
        }
        match action {
            // A rename may still be running: the selected row could still
            // carry the old name.
            Action::Open if self.file_ops.is_busy() => {}
            Action::Rename => self.start_inline_rename(),
            Action::Checksum => {
                let files = self.explorer.target_files();
                if files.is_empty() {
                    self.toasts.error("Select a file first");
                } else {
                    self.checksum = Some(ChecksumView::new(files, Algo::Sha256));
                }
            }
            Action::PreviousVersions => match &self.explorer.targets()[..] {
                [one] => {
                    let waker = self.workers.waker();
                    self.versions = Some(VersionsView::new(one.clone(), waker));
                }
                _ => self.toasts.error("Select one file or folder first"),
            },
            Action::CommandPalette => self.palette = Some(Picker::new("Type a command…")),
            Action::EditPath => {
                let start = self.explorer.current.dir.clone().unwrap_or_default();
                let mut edit = PathEdit::new(&start);
                edit.run_commands = self.run_commands && !self.explorer.is_remote();
                self.path_edit = Some(edit);
            }
            Action::ConnectServer => {
                let start = self.explorer.current.dir.clone().unwrap_or_default();
                let mut edit = PathEdit::with_text(&start, "sftp://");
                edit.run_commands = false;
                self.path_edit = Some(edit);
            }
            Action::HintJump => self.start_hints(),
            Action::SetMark => self.pending = Some(Pending::SetMark),
            Action::SortMenu => self.pending = Some(Pending::Sort),
            Action::Tag => self.pending = Some(Pending::Tag),
            Action::ToggleHidden => self.toggle_view(
                |s| &mut s.show_hidden,
                "Showing hidden files",
                "Hiding hidden files",
            ),
            Action::ToggleSystemFiles => self.toggle_view(
                |s| &mut s.show_system,
                "Showing protected system files (with hidden files shown)",
                "Hiding protected system files",
            ),
            Action::ToggleExtensions => self.toggle_view(
                |s| &mut s.hide_extensions,
                "Hiding file extensions",
                "Showing file extensions",
            ),
            Action::ToggleDetails => self.toggle_view(
                |s| &mut s.details,
                "Showing detail columns",
                "Hiding detail columns",
            ),
            Action::ZoomIn | Action::ZoomOut | Action::ZoomReset => {
                match action {
                    Action::ZoomIn => self.ui_state.zoom_by(1.0),
                    Action::ZoomOut => self.ui_state.zoom_by(-1.0),
                    _ => {
                        self.ui_state.zoom = 1.0;
                        1.0
                    }
                };
                self.ui_state_dirty = true;
                let percent = (self.ui_state.zoom_factor() * 100.0).round();
                self.toasts.info(format!("Zoom {percent}%"));
            }
            Action::Share => self.share(),
            Action::MakeDefaultFileManager => self.set_default_manager(true),
            Action::RestoreFileExplorer => self.set_default_manager(false),
            Action::SendTo => {
                if !self.explorer.targets().is_empty() {
                    self.send_to = Some(crate::send_to::SendTo::new(now_secs() as f64));
                }
            }
            Action::KeepOnDevice => self.set_cloud_pinned(true),
            Action::FreeUpSpace => self.set_cloud_pinned(false),
            Action::ViewColumns => self.set_view(ViewMode::Columns, GroupBy::None),
            Action::ViewList => self.set_view(ViewMode::List, self.explorer.group),
            Action::ViewGrid if self.explorer.view == ViewMode::Grid => {
                self.set_view(ViewMode::Columns, GroupBy::None)
            }
            Action::ViewGrid => self.set_view(ViewMode::Grid, self.explorer.group),
            Action::GroupNext => self.group_by(self.explorer.group.next()),
            Action::GroupByNone => self.group_by(GroupBy::None),
            Action::GroupByType => self.group_by(GroupBy::Type),
            Action::GroupByModified => self.group_by(GroupBy::Modified),
            Action::GroupBySize => self.group_by(GroupBy::Size),
            Action::GroupByKind => self.group_by(GroupBy::Kind),
            Action::ToggleToolbar => {
                self.ui_state.toolbar = !self.ui_state.toolbar;
                self.ui_state_dirty = true;
            }
            Action::ToggleSystemIcons => {
                let themed = !self.ui_state.themed_icons;
                self.ui_state.themed_icons = themed;
                self.ui_state_dirty = true;
                crate::sys_icons::set_enabled(!themed);
                self.toasts.info(if themed {
                    "Using Ferrite's file icons"
                } else {
                    "Using the system's file icons"
                });
            }
            Action::ToggleSidebar => {
                self.ui_state.sidebar = !self.ui_state.sidebar;
                self.ui_state_dirty = true;
            }
            Action::MountImage => {
                let images: Vec<PathBuf> = self
                    .target_files()
                    .into_iter()
                    .filter(|p| ferrite_core::opener::is_disk_image(p))
                    .collect();
                if images.is_empty() {
                    self.toasts
                        .error("Select an .iso, .vhd or .vhdx file to mount");
                } else {
                    self.launch(Launch::Mount, images);
                }
            }
            Action::Eject => {
                let root = self
                    .explorer
                    .current
                    .dir
                    .as_deref()
                    .and_then(|d| d.ancestors().last())
                    .map(Path::to_path_buf);
                match root {
                    Some(root) if !self.home.as_deref().is_some_and(|h| h.starts_with(&root)) => {
                        self.eject(root)
                    }
                    _ => self
                        .toasts
                        .error("This folder is not on a drive Ferrite can eject"),
                }
            }
            Action::PinFolder => {
                if let Some(dir) = self.pin_target() {
                    self.toggle_pin(dir);
                }
            }
            Action::Back => {
                self.explorer.go_back();
            }
            Action::Filter => self.start_filter(),
            Action::SelectAll => self.explorer.select_all(),
            Action::SelectNone => self.explorer.select_none(),
            Action::InvertSelection => self.explorer.invert_selection(),
            Action::OpenWith => {
                let files = self.target_files();
                self.launch(Launch::OpenWith, files);
            }
            Action::RunAsAdmin => {
                let files = self.target_files();
                self.launch(Launch::RunAsAdmin, files);
            }
            Action::Properties => {
                let mut targets = self.explorer.targets();
                if targets.is_empty() {
                    targets.extend(self.explorer.current.dir.clone());
                }
                if !targets.is_empty() {
                    let waker = self.workers.waker();
                    self.properties = Some(PropertiesView::new(targets, waker));
                }
            }
            Action::KeyPreset => {
                self.preset_picker = Some(Picker::new("Choose your keys…"));
            }
            Action::ShowInSystem => {
                let target = self.explorer.targets().into_iter().next();
                let target = target.or_else(|| self.explorer.current.dir.clone());
                self.launch(Launch::Reveal, target.into_iter().collect());
            }
            Action::Forward => {
                self.explorer.go_forward();
            }
            Action::SortByName => self.sort_by(SortKey::Name),
            Action::SortBySize => self.sort_by(SortKey::Size),
            Action::SortByModified => self.sort_by(SortKey::Modified),
            Action::SortByType => self.sort_by(SortKey::Type),
            Action::ReverseSort => {
                let order = self.ui_state.sort;
                self.set_sort(order.choose(order.key));
            }
            Action::JumpToMark => self.pending = Some(Pending::JumpToMark),
            Action::Cancel if self.disk_map_active && self.disk_types.clear_highlight() => {}
            Action::Cancel => {
                self.explorer.select_none();
                self.filtering = None;
                self.explorer.clear_filter();
                self.disk_map_active = false;
                self.explorer.exit_visual();
                self.pending = None;
                self.hints = None;
            }
            Action::Undo => self.file_ops.request(Request::Undo),
            Action::Redo => self.file_ops.request(Request::Redo),
            Action::PauseOps => match self.file_ops.toggle_pause() {
                Some(true) => self.toasts.info("Paused"),
                Some(false) => {}
                None => self.toasts.info("No copy or move is running"),
            },
            Action::CancelOps => {
                if !self.file_ops.cancel_running() {
                    self.toasts.info("No copy or move is running");
                }
            }
            Action::Copy | Action::Cut => self.copy(action == Action::Cut),
            Action::CopyPath => self.copy_paths(true),
            Action::CopyName => self.copy_paths(false),
            Action::Paste => self.paste(),
            Action::Trash => self.trash(),
            Action::BulkRename => self.start_rename(),
            Action::NewFolder => self.new_folder(),
            Action::NewFile => {
                let kind = self.new_kinds.text();
                self.new_file(kind);
            }
            Action::NewItem => {
                self.new_kinds.load();
                let name = self
                    .explorer
                    .current
                    .selected_entry()
                    .map(|e| e.name.clone());
                self.new_menu = Some(NewMenu::new(name));
            }
            Action::NewShortcut => self.new_shortcut(),
            Action::Compress => self.compress(),
            Action::ExtractHere => self.extract_here(),
            Action::ExtractTo => self.ask_extract_to(),
            Action::Refresh => {
                // Ask a server that did not answer again, not from memory.
                if let Some(server) = self
                    .explorer
                    .current
                    .dir
                    .as_deref()
                    .and_then(ferrite_core::netprobe::server_of)
                {
                    ferrite_core::netprobe::forget(&server);
                }
                self.explorer.refresh(None);
            }
            Action::Search => {
                if self.index.is_some() {
                    let mut search = SearchView::default();
                    search.tags = Arc::clone(&self.tags);
                    if !self.explorer.is_remote() {
                        search.root = self.explorer.current.dir.clone();
                    }
                    self.search = Some(search);
                } else {
                    self.toasts
                        .error("Search needs the file index, which is off");
                }
            }
            Action::FrecencyJump => self.jump = Some(JumpView::default()),
            Action::Timeline => self.open_timeline(),
            Action::LargestFiles => self.open_largest(),
            Action::FindDuplicates => self.open_duplicates(),
            Action::CleanUp => {
                if let Some(dir) = self.explorer.current.dir.clone() {
                    let places = ferrite_core::cleanup::Places::current();
                    let rules = ferrite_core::cleanup::rules(&places, &self.cleanup_settings);
                    self.open_list(TimelineView::cleanup(dir, rules));
                }
            }
            Action::TrashGroup => self
                .toasts
                .info("Open Clean up suggestions first (Shift+C)"),
            Action::Drives => self.drives = Some(DrivesView::default()),
            Action::AnalyzeDrive => {
                self.drives = Some(DrivesView::analyzing());
            }
            Action::ContextMenu => self.context_menu_from_keys(),
            Action::RecycleBin => self.open_list(TimelineView::recycle_bin()),
            Action::EmptyRecycleBin => {
                self.empty_bin_when_loaded = true;
                self.open_list(TimelineView::recycle_bin());
            }
            Action::KeepThisCopy | Action::KeepOldestCopies | Action::KeepNewestCopies => {
                self.toasts
                    .info("Find duplicate files first (Shift+U), then pick what to keep");
            }
            Action::ExportCsv => self.export_sizes(),
            Action::ToggleTerminal => self.toggle_terminal(),
            Action::NewTab => self.new_tab(),
            Action::NewWindow => crate::new_window::open(&self.start_dir()),
            Action::Settings => self.open_settings(),
            Action::CloseTab => self.close_tab(),
            Action::NextTab => self.cycle_tab(1),
            Action::PrevTab => self.cycle_tab(-1),
            Action::SplitVertical => self.split(Axis::Vertical),
            Action::SplitHorizontal => self.split(Axis::Horizontal),
            Action::ClosePane => self.close_pane(),
            Action::NextPane => self.cycle_pane(1),
            Action::PrevPane => self.cycle_pane(-1),
            Action::ComparePanes => self.toggle_compare(),
            Action::CopyDifferences => self.copy_differences(),
            Action::CopyToPane => self.transfer_to_pane(true),
            Action::MoveToPane => self.transfer_to_pane(false),
            Action::SaveWorkspace => self.prompt_workspace_name(),
            Action::OpenWorkspace => self.open_workspace_picker(),
            Action::Workspace(slot) => self.restore_slot(usize::from(slot)),
            Action::ToggleSizeBars => {
                self.size_bars = !self.size_bars;
                for ex in std::iter::once(&mut self.explorer).chain(self.panes.values_mut()) {
                    ex.size_bars = self.size_bars;
                }
            }
            Action::FrameStats => self.frames.show = !self.frames.show,
            Action::WiderPreview | Action::NarrowerPreview | Action::ResetColumns => {
                let ex = &mut self.explorer;
                ex.widths = match action {
                    Action::WiderPreview => ex.widths.scaled(0.9),
                    Action::NarrowerPreview => ex.widths.scaled(1.1),
                    _ => ColumnWidths::default(),
                };
                ex.widths_changed = true;
            }
            Action::DiskMap => {
                self.disk_map_active = !self.disk_map_active;
                self.timeline_active = false;
            }
            Action::DiskChanges => {
                let on = !(self.disk_map_active && self.disk_types.changes);
                self.disk_types.changes = on;
                self.disk_types.highlight = None;
                self.disk_map_active = true;
                self.timeline_active = false;
            }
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
        if paths.iter().any(|p| remote::is_remote(p)) {
            // Other programs can't use these. Ours is the newest copy now.
            self.sys_clip.ours = Some(ferrite_core::sys_clipboard::sequence());
        } else {
            self.sys_clip.write(paths.clone(), cut);
        }
        self.clipboard = Some(Clipboard { paths, cut });
        self.explorer.exit_visual();
    }

    /// Puts the selected paths (quoted, like Explorer's "Copy as path") or
    /// names on the clipboard as text, one per line.
    fn copy_paths(&mut self, full: bool) {
        let paths = self.explorer.targets();
        if paths.is_empty() {
            return;
        }
        let lines: Vec<String> = paths
            .iter()
            .map(|p| match (full, p.file_name()) {
                (true, _) | (false, None) => format!("\"{}\"", remote::display(p)),
                (false, Some(name)) => name.to_string_lossy().into_owned(),
            })
            .collect();
        let what = if full { "path" } else { "name" };
        self.toasts.info(match lines.as_slice() {
            [one] => format!("Copied {what} {one}"),
            many => format!("Copied {} {what}s", many.len()),
        });
        self.copy_text = Some(lines.join("\r\n"));
    }

    /// Pastes what another program copied (files, an image or text) when
    /// the system clipboard changed after Ferrite's last copy; otherwise
    /// Ferrite's own clipboard.
    fn paste(&mut self) {
        if self.sys_clip.changed_elsewhere()
            && let Some(dest) = self.explorer.current.dir.clone()
        {
            let stamp = chrono::Local::now().format("%Y-%m-%d %H.%M.%S");
            let (Some(image), Some(text)) = (
                self.free_path(&format!("Pasted image {stamp}.png")),
                self.free_path(&format!("Pasted text {stamp}.txt")),
            ) else {
                return;
            };
            self.sys_clip.paste(PasteTarget { dest, image, text });
            return;
        }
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

    /// Creates a file of `kind` and starts renaming it in place.
    fn new_file(&mut self, kind: ferrite_core::new_file::NewKind) {
        let Some(path) = self.free_path(&kind.file_name()) else {
            return;
        };
        let select = path.file_name().map(|n| n.to_string_lossy().into_owned());
        self.rename_created = Some(path.clone());
        self.file_ops.request(Request::Run {
            ops: vec![Op::CreateFile {
                path,
                template: kind.template,
                data: kind.data,
            }],
            label: None,
            select,
        });
    }

    /// A shortcut (`.lnk`, or a symlink off Windows) to the selected item.
    fn new_shortcut(&mut self) {
        let Some(target) = self.explorer.current.selected_path() else {
            return;
        };
        let Some(path) = self.free_path(&ferrite_core::ops::link_name(&target)) else {
            return;
        };
        let select = path.file_name().map(|n| n.to_string_lossy().into_owned());
        self.file_ops.request(Request::Run {
            ops: vec![Op::Link { target, path }],
            label: None,
            select,
        });
    }

    /// Starts the in-place rename of a just-created file once it is the
    /// selected row.
    fn rename_when_created(&mut self) {
        let Some(want) = &self.rename_created else {
            return;
        };
        if self.explorer.current.selected_path().as_ref() == Some(want) {
            self.rename_created = None;
            self.start_inline_rename();
        } else if self.explorer.current.dir.as_deref() != want.parent() {
            self.rename_created = None; // the user went elsewhere
        }
    }

    /// Windows preset: letters typed quickly jump to the first name that
    /// starts with them (case ignored), as in File Explorer. A pause of a
    /// second starts a new name.
    fn type_ahead_input(&mut self, ctx: &Context) {
        let (typed, now) = ctx.input_mut(|i| {
            let mut typed = String::new();
            i.events.retain(|e| match e {
                egui::Event::Text(t) if !t.chars().any(char::is_control) => {
                    typed.push_str(t);
                    false
                }
                _ => true,
            });
            (typed, i.time)
        });
        if typed.is_empty() {
            return;
        }
        let (buffer, last) = &mut self.type_ahead;
        if now - *last > 1.0 {
            buffer.clear();
        }
        *last = now;
        buffer.push_str(&typed.to_lowercase());
        let prefix = buffer.clone();
        // One letter repeated cycles through names with that letter.
        let mut chars = prefix.chars();
        let first = chars.next();
        let cycle = prefix.chars().count() > 1 && chars.all(|c| Some(c) == first);
        let entries = &self.explorer.current.entries;
        let starts = |i: usize| entries[i].name.to_lowercase().starts_with(&prefix);
        let found = if cycle {
            let letter = first.map(String::from).unwrap_or_default();
            let after = self.explorer.current.selected.map_or(0, |s| s + 1);
            let named = |i: &usize| entries[*i].name.to_lowercase().starts_with(&letter);
            (after..entries.len())
                .find(named)
                .or_else(|| (0..after).find(named))
        } else {
            (0..entries.len()).find(|&i| starts(i))
        };
        if let Some(i) = found {
            self.explorer.click(ColumnRole::Current, i);
        }
    }

    /// The Vim / Windows key choice (also offered on first run).
    fn preset_ui(&mut self, ctx: &Context, screen: Rect) {
        let Some(picker) = &mut self.preset_picker else {
            return;
        };
        let items = [
            (
                Preset::Vim,
                "Vim-style: j/k move, f jumps, letters run commands".to_owned(),
            ),
            (
                Preset::Windows,
                "Windows-style: File Explorer's keys, typing jumps to a name".to_owned(),
            ),
        ];
        let current = self.keymap.preset;
        let detail = move |p: &Preset| (*p == current).then(|| "current".to_owned());
        match picker.ui(ctx, screen, &items, detail) {
            PickerOutcome::Open => {}
            PickerOutcome::Close => self.preset_picker = None,
            PickerOutcome::Run(preset) => {
                self.preset_picker = None;
                self.choose_preset(preset);
            }
        }
    }

    /// Applies `preset` now and saves it in `keys.toml`.
    pub fn choose_preset(&mut self, preset: Preset) {
        let text = self
            .config_texts
            .get("keys.toml")
            .cloned()
            .unwrap_or_else(Keymap::default_toml);
        let text = crate::keymap::set_preset(&text, preset);
        self.apply_config("keys.toml", &text);
        if let Some(path) = self.keys_file.clone() {
            let bytes = text.into_bytes();
            drop(self.workers.submit(Command::WriteFile { path, bytes }));
        }
        let name = match preset {
            Preset::Vim => "Vim-style",
            Preset::Windows => "Windows-style",
        };
        self.toasts.info(format!(
            "{name} keys on · change them with “Choose keys” in Ctrl+K"
        ));
    }

    fn new_menu_ui(&mut self, ctx: &Context, screen: Rect) {
        let Some(menu) = &mut self.new_menu else {
            return;
        };
        let Some(outcome) = menu.ui(ctx, screen, self.new_kinds.get()) else {
            return;
        };
        self.new_menu = None;
        match outcome {
            Some(Choice::Folder) => self.new_folder(),
            Some(Choice::Shortcut) => self.new_shortcut(),
            Some(Choice::File(kind)) => self.new_file(kind),
            None => {}
        }
    }

    /// Extracts the selected archives next to themselves (each into a new
    /// folder named after it), or, inside an archive, the selected items
    /// into the folder holding the archive.
    fn extract_here(&mut self) {
        let targets = self.explorer.targets();
        let Some(dir) = self.explorer.current.dir.clone() else {
            return;
        };
        if let Some(outside) =
            archive_ancestor(&dir).and_then(|a| a.parent().map(Path::to_path_buf))
        {
            self.extract_into(targets, outside);
            return;
        }
        let mut names = self.current_names();
        let mut ops = Vec::new();
        for archive in targets
            .into_iter()
            .filter(|t| ferrite_core::archive::is_archive(t))
        {
            let name = archive_stem(&archive);
            let dest = unique_destination(&dir, &name, |p| {
                p.file_name()
                    .is_some_and(|n| names.iter().any(|e| same_name(e, &n.to_string_lossy())))
            });
            names.push(
                dest.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            );
            ops.push(Op::Extract {
                archive,
                inner: String::new(),
                dest,
            });
        }
        if ops.is_empty() {
            self.toasts
                .info("Select a zip, tar or tar.gz archive to extract");
            return;
        }
        self.file_ops.request(Request::Run {
            ops,
            label: None,
            select: None,
        });
    }

    /// Asks which folder to extract the selection into.
    fn ask_extract_to(&mut self) {
        let targets = self.explorer.targets();
        let Some(dir) = self.explorer.current.dir.clone() else {
            return;
        };
        let inside = archive_ancestor(&dir);
        let archives = targets.iter().all(|t| ferrite_core::archive::is_archive(t));
        if targets.is_empty() || inside.is_none() && !archives {
            self.toasts
                .info("Select a zip, tar or tar.gz archive, or items inside one");
            return;
        }
        let suggest = match (&inside, targets.as_slice()) {
            (Some(archive), _) => archive.parent().unwrap_or(&dir).to_path_buf(),
            (None, [one]) => self
                .free_path(&archive_stem(one))
                .unwrap_or_else(|| dir.clone()),
            (None, _) => dir.clone(),
        };
        self.renaming_workspace = None;
        self.extract_to = Some(targets);
        self.prompt = Some(Prompt::new(
            "Extract to…",
            suggest.to_string_lossy().into_owned(),
            "A new folder for the contents (several archives get a subfolder each)".to_owned(),
        ));
    }

    /// Extracts `sources` into the folder `dest`: items inside an archive
    /// are copied out (asking about clashes); a single archive's contents
    /// go straight into `dest`, several archives get a folder each.
    fn extract_into(&mut self, sources: Vec<PathBuf>, dest: PathBuf) {
        let on_disk = sources.iter().all(|t| ferrite_core::archive::is_archive(t))
            && self
                .explorer
                .current
                .dir
                .as_deref()
                .is_none_or(|d| archive_ancestor(d).is_none());
        if !on_disk {
            self.file_ops.request(Request::Transfer {
                sources,
                dest,
                copy: true,
            });
            return;
        }
        let ops = match sources.as_slice() {
            [one] => vec![Op::Extract {
                archive: one.clone(),
                inner: String::new(),
                dest,
            }],
            _ => sources
                .into_iter()
                .map(|archive| Op::Extract {
                    dest: dest.join(archive_stem(&archive)),
                    archive,
                    inner: String::new(),
                })
                .collect(),
        };
        self.file_ops.request(Request::Run {
            ops,
            label: None,
            select: None,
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
        // Every chosen row (VISUAL range or picks) in folder order, else the
        // selected one.
        let rows: Vec<usize> = if self.explorer.targets().len() > 1 {
            (0..current.entries.len())
                .filter(|&i| self.explorer.is_chosen(i))
                .collect()
        } else {
            vec![selected]
        };
        let focus = rows.iter().position(|&i| i == selected).unwrap_or(0);
        let old: Vec<String> = rows
            .iter()
            .filter_map(|&i| current.entries.get(i))
            .map(|e| e.name.clone())
            .collect();
        if old.is_empty() {
            return;
        }
        self.rename = Some(RenameSession::new(dir, old, self.current_names(), focus));
    }

    /// F2: renames the selected item in place; with a VISUAL range of
    /// several items, opens bulk rename instead.
    fn start_inline_rename(&mut self) {
        if self.explorer.targets().len() > 1 {
            self.start_rename();
            return;
        }
        self.explorer.exit_visual();
        let current = &self.explorer.current;
        let (Some(dir), Some(entry)) = (current.dir.clone(), current.selected_entry()) else {
            return;
        };
        self.inline_rename = Some(InlineRename::new(dir, entry.name.clone(), entry.is_dir()));
        self.explorer.current.scroll_to_selected = true;
    }

    /// Enter applies, Esc cancels, Tab / Shift+Tab apply and rename the next
    /// / previous item. Other keys go to the text box. Selecting another
    /// row (with the mouse) applies too.
    fn inline_rename_input(&mut self, ctx: &Context) {
        let (esc, enter, tab, back_tab) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::Escape),
                i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::Tab),
                i.consume_key(Modifiers::SHIFT, Key::Tab),
            )
        });
        let Some(edit) = &self.inline_rename else {
            return;
        };
        if esc {
            self.inline_rename = None;
            return;
        }
        let moved_away = self.explorer.current.selected_name() != Some(edit.old.as_str())
            || self.explorer.current.dir.as_ref() != Some(&edit.dir);
        if moved_away {
            self.finish_inline_rename(None);
        } else if enter {
            self.finish_inline_rename(Some(0));
        } else if tab {
            self.finish_inline_rename(Some(1));
        } else if back_tab {
            self.finish_inline_rename(Some(-1));
        }
    }

    /// Applies the inline rename. `then` is `Some(step)` to select the row
    /// `step` away afterwards (and rename it, for a non-zero step), or None
    /// when the user already selected something else. A bad name keeps the
    /// box open with a toast.
    fn finish_inline_rename(&mut self, then: Option<isize>) {
        let Some(edit) = &self.inline_rename else {
            return;
        };
        let existing = self.current_names();
        let next = then.filter(|&s| s != 0).and_then(|step| {
            let current = &self.explorer.current;
            let here = current.selected? as isize;
            let entry = current.entries.get(usize::try_from(here + step).ok()?)?;
            Some((entry.name.clone(), entry.is_dir()))
        });
        match edit.apply(&existing) {
            Err(message) if then.is_some() => {
                self.toasts.error(message);
                return;
            }
            Err(message) => self.toasts.error(format!("Not renamed: {message}")),
            Ok(Apply::Unchanged) => {}
            Ok(Apply::Rename { ops, new }) => {
                let select = match (&next, then) {
                    (Some((name, _)), _) => Some(name.clone()),
                    (None, Some(_)) => Some(new),
                    (None, None) => None,
                };
                self.file_ops.request(Request::Run {
                    ops,
                    label: None,
                    select,
                });
            }
        }
        let dir = edit.dir.clone();
        self.inline_rename = None;
        if let Some((name, is_dir)) = next {
            self.explorer.navigate_to(dir.clone(), Some(name.clone()));
            self.inline_rename = Some(InlineRename::new(dir, name, is_dir));
        }
    }

    /// Draws the inline rename box over its row, if that row is on screen.
    fn inline_rename_ui(&mut self, ui: &mut Ui) {
        let Some(edit) = &mut self.inline_rename else {
            return;
        };
        let current = &self.explorer.current;
        let Some(index) = current.entries.iter().position(|e| e.name == edit.old) else {
            return;
        };
        let row = self
            .explorer
            .visible
            .iter()
            .find(|r| r.role == ColumnRole::Current && r.index == index);
        if let Some(row) = row {
            edit.ui(ui, row.rect);
        }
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
        let layout = view::columns_layout(body, true, &self.explorer.widths);
        let left = layout
            .columns
            .iter()
            .find(|(role, _)| *role == ColumnRole::Child)
            .or(layout.columns.last())
            .map_or(body.left(), |(_, rect)| rect.left());
        let rect = Rect::from_min_max(pos2(left, body.top()), body.max);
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
            Pending::Tag => self.tag_selection(letter),
            Pending::Sort => match letter {
                'n' => self.sort_by(SortKey::Name),
                's' => self.sort_by(SortKey::Size),
                'm' | 'd' => self.sort_by(SortKey::Modified),
                't' | 'e' => self.sort_by(SortKey::Type),
                'r' => self.dispatch(Action::ReverseSort),
                _ => {}
            },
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
            self.ui_state.marks.insert(letter.to_string(), path);
            self.ui_state_dirty = true;
        }
    }

    /// Status line while choosing a mark: the letters set and where they
    /// point.
    fn marks_hint(&self) -> String {
        if self.ui_state.marks.is_empty() {
            return "No marks yet (m<letter> sets one)   ·   Esc cancels".to_owned();
        }
        let marks: Vec<String> = self
            .ui_state
            .marks
            .iter()
            .map(|(letter, path)| {
                let name = path.file_name().unwrap_or(path.as_os_str());
                format!("{letter} {}", name.to_string_lossy())
            })
            .collect();
        format!("Jump to mark:  {}   ·   Esc cancels", marks.join("  ·  "))
    }

    pub fn jump_to_mark(&mut self, letter: char) {
        match self.ui_state.marks.get(&letter.to_string()).cloned() {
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

    /// Starts typing a filter for the current folder (editing the one it
    /// has, if any).
    fn start_filter(&mut self) {
        let query = self.explorer.current.filter().map(|f| f.query().to_owned());
        self.filtering = Some(query.unwrap_or_default());
    }

    /// Applies typed text to the filter. Enter keeps the filter and goes
    /// back to the keys; Esc clears it; arrows move through the matches.
    fn filter_input(&mut self, ctx: &Context) {
        let (esc, enter, backspace, down, up) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::Escape),
                i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::Backspace),
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
            )
        });
        let typed = Self::typed_chars(ctx);
        let Some(query) = &mut self.filtering else {
            return;
        };
        if esc {
            self.filtering = None;
            self.explorer.clear_filter();
            return;
        }
        let before = query.clone();
        if backspace {
            query.pop();
        }
        query.extend(typed);
        if *query != before {
            let query = query.clone();
            self.explorer.set_filter(&query);
        }
        if down {
            self.explorer.perform(Action::MoveDown);
        }
        if up {
            self.explorer.perform(Action::MoveUp);
        }
        if enter {
            self.filtering = None;
        }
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
        let outcome = edit.ui(ui, bar, &mut self.workers, self.home.as_deref());
        match outcome {
            path_edit::Outcome::Editing => {}
            path_edit::Outcome::Cancel => self.path_edit = None,
            path_edit::Outcome::Navigate { dir, select } => {
                self.path_edit = None;
                self.explorer.navigate_to(dir, select);
            }
            path_edit::Outcome::Run { command, dir } => {
                self.path_edit = None;
                self.launcher.run_command(command, dir);
            }
        }
    }

    fn palette_ui(&mut self, ctx: &Context, screen: Rect) {
        if self.palette.is_none() {
            return;
        }
        let items: Vec<(PaletteEntry, String)> = Action::ALL
            .iter()
            .filter(|a| a.available())
            .map(|a| (PaletteEntry::Action(*a), a.title().to_owned()))
            .chain(
                self.plugin_commands_for_selection(false)
                    .into_iter()
                    .map(|(id, title)| (PaletteEntry::Plugin(id), title)),
            )
            .collect();
        let Some(picker) = &mut self.palette else {
            return;
        };
        let keymap = &self.keymap;
        let detail = |entry: &PaletteEntry| match entry {
            PaletteEntry::Action(a) => palette::shortcut_label(keymap, a),
            PaletteEntry::Plugin(id) => Some(
                keymap
                    .plugin_shortcut(id)
                    .map_or_else(|| "plugin".to_owned(), |c| c.label()),
            ),
        };
        match picker.ui(ctx, screen, &items, detail) {
            PickerOutcome::Open => {}
            PickerOutcome::Close => self.palette = None,
            PickerOutcome::Run(entry) => {
                self.palette = None;
                match entry {
                    PaletteEntry::Action(action) => self.dispatch(action),
                    PaletteEntry::Plugin(id) => self.run_plugin(&id),
                }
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
            let galley =
                painter.layout_no_wrap(label.to_uppercase(), font.clone(), theme::bg_app());
            let size = galley.size() + vec2(12.0, 6.0);
            let rect = Rect::from_min_size(
                pos2(row.rect.left() + 4.0, row.rect.center().y - size.y / 2.0),
                size,
            );
            painter.rect_filled(rect, 6, theme::ember());
            painter.galley(rect.center() - galley.size() / 2.0, galley, theme::bg_app());
            if !mode.typed.is_empty() {
                let typed_w = rect.width() * mode.typed.len() as f32 / label.len() as f32;
                painter.rect_filled(
                    Rect::from_min_size(rect.min, vec2(typed_w, rect.height())),
                    6,
                    theme::with_opacity(theme::bg_app(), 0.35),
                );
            }
        }
    }

    // -- Tabs and panes ------------------------------------------------------

    /// The panes' area and, when the terminal is open, the terminal's.
    /// The command bar, and back / forward / up in the path bar.
    fn toolbar_ui(&mut self, ui: &mut Ui, layout: &chrome::Layout) {
        let Some(strip) = layout.toolbar else {
            return;
        };
        let bar = layout.path_bar;
        let left = bar.left() - theme::NAV_WIDTH + theme::BAR_PADDING_X - 6.0;
        let (_, nav) = toolbar::nav_buttons(ui, left, bar.center().y, &self.keymap);
        let view = toolbar::ViewState {
            hidden: self.ui_state.show_hidden,
            extensions: !self.ui_state.hide_extensions,
            system: self.ui_state.show_system,
            details: self.ui_state.details,
            size_bars: self.explorer.size_bars,
            preview: self.explorer.show_preview,
            sidebar: self.ui_state.sidebar,
            terminal: self.terminal_open,
        };
        let clicked = toolbar::show(ui, strip, &self.keymap, &view);
        if let Some(action) = nav.or(clicked) {
            self.queued.push(action);
        }
    }

    /// Draws the sidebar at the left of `body` when it is on and there is
    /// room, and returns the rest of the body.
    fn sidebar_ui(&mut self, ui: &mut Ui, body: Rect) -> Rect {
        let width = theme::SIDEBAR_WIDTH;
        if !self.ui_state.sidebar || body.width() < width + 2.0 * theme::MIN_COLUMN_WIDTH {
            self.sidebar_zones.clear();
            return body;
        }
        let side = Rect::from_min_size(body.min, vec2(width, body.height()));
        let places = sidebar::Places {
            pinned: &self.ui_state.pinned,
            special: &self.special_folders,
            home: self.home.as_deref(),
            current: self.explorer.current.dir.as_deref(),
            bin: Action::RecycleBin.available(),
        };
        let mut child = ui.new_child(UiBuilder::new().max_rect(side));
        child.set_clip_rect(side);
        let (outcome, zones) = self.sidebar.show(&mut child, side, &places);
        self.sidebar_zones = zones;
        match outcome {
            sidebar::Outcome::None => {}
            sidebar::Outcome::Open(dir) => {
                self.timeline_active = false;
                self.explorer.navigate_to(dir, None);
            }
            sidebar::Outcome::Unpin(dir) => self.toggle_pin(dir),
            sidebar::Outcome::RecycleBin => self.dispatch(Action::RecycleBin),
            sidebar::Outcome::Eject(root) => self.eject(root),
        }
        body.with_min_x(side.right())
    }

    /// Pins `dir` to the sidebar or unpins it.
    fn toggle_pin(&mut self, dir: PathBuf) {
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| dir.display().to_string());
        let pinned = self.ui_state.toggle_pin(&dir);
        self.ui_state_dirty = true;
        self.toasts.info(if pinned {
            format!("Pinned {name} to the sidebar")
        } else {
            format!("Unpinned {name}")
        });
    }

    /// The folder Pin acts on: the selected folder, else the current one.
    fn pin_target(&self) -> Option<PathBuf> {
        let current = &self.explorer.current;
        match current.selected_entry() {
            Some(entry) if entry.is_dir() => current.selected_path(),
            _ => current.dir.clone(),
        }
    }

    fn split_body(&self, body: Rect) -> (Rect, Option<Rect>) {
        if !self.terminal_open || self.terminal.is_none() {
            return (body, None);
        }
        let height = (body.height() * theme::TERMINAL_SHARE).clamp(
            120.0_f32.min(body.height()),
            (body.height() - 160.0).max(120.0),
        );
        let top = body.bottom() - height;
        let panes = Rect::from_min_max(body.min, pos2(body.right(), top));
        let term = Rect::from_min_max(pos2(body.left(), top), body.max);
        (panes, Some(term))
    }

    fn pane(&self, id: PaneId) -> Option<&Explorer> {
        if id == self.tabs[self.active_tab].focus {
            Some(&self.explorer)
        } else {
            self.panes.get(&id)
        }
    }

    fn pane_dir(&self, id: PaneId) -> Option<PathBuf> {
        self.pane(id).and_then(|ex| ex.current.dir.clone())
    }

    fn dir_label(&self, dir: Option<&Path>) -> String {
        dir.map(|d| ferrite_core::paths::breadcrumb(d, self.home.as_deref()))
            .and_then(|crumbs| crumbs.last().cloned())
            .unwrap_or_default()
    }

    fn tab_title(&self, i: usize) -> String {
        let tab = &self.tabs[i];
        let name = self.dir_label(self.pane_dir(tab.focus).as_deref());
        match tab.root.leaves().len() {
            1 => name,
            n => format!("{name} +{}", n - 1),
        }
    }

    /// Draws the active tab's panes; returns the focused pane's body.
    fn draw_panes(&mut self, ui: &mut Ui, area: Rect) -> Rect {
        let tab = &self.tabs[self.active_tab];
        let focus = tab.focus;
        let multi = tab.root.leaves().len() > 1;
        let gap = if multi { theme::PANE_GAP } else { 0.0 };
        let placed = tab
            .root
            .layout([area.left(), area.top(), area.width(), area.height()], gap);
        let pressed = ui.input(|i| {
            i.pointer
                .primary_pressed()
                .then(|| i.pointer.interact_pos())
                .flatten()
        });
        let mut zones = Vec::new();
        let mut clicked = None;
        let mut active = area;
        for (id, [x, y, w, h]) in placed {
            let rect = Rect::from_min_size(pos2(x, y), vec2(w, h));
            let body = if multi {
                let label = match self.pane_dir(id) {
                    Some(dir) => finder::tilde(&dir.to_string_lossy(), self.home.as_deref()),
                    None => String::new(),
                };
                pane_header(ui, rect, &label, id == focus);
                rect.with_min_y(rect.top() + theme::PANE_HEADER_HEIGHT)
            } else {
                rect
            };
            let others: Vec<DropZone> = self
                .zones
                .iter()
                .filter(|(pane, _)| *pane != id)
                .flat_map(|(_, z)| z.iter().cloned())
                .chain(self.sidebar_zones.iter().cloned())
                .collect();
            let ex = if id == focus {
                &mut self.explorer
            } else {
                match self.panes.get_mut(&id) {
                    Some(ex) => ex,
                    None => continue,
                }
            };
            let mut child = ui.new_child(
                UiBuilder::new()
                    .id_salt(("ferrite_pane", id))
                    .max_rect(body),
            );
            child.set_clip_rect(body.intersect(ui.clip_rect()));
            zones.push((id, view::show(&mut child, ex, &others)));
            if id == focus {
                active = body;
            }
            if pressed.is_some_and(|p| rect.contains(p)) {
                clicked = Some(id);
            }
            if multi {
                let (stroke, color) = if id == focus {
                    (1.5, theme::ember())
                } else {
                    (1.0, theme::with_opacity(theme::text(), 0.08))
                };
                ui.painter().rect_stroke(
                    rect,
                    theme::CHIP_RADIUS,
                    egui::Stroke::new(stroke, color),
                    egui::StrokeKind::Inside,
                );
            }
        }
        self.zones = zones;
        if multi {
            self.pane_dividers(ui, area, gap);
        }
        if let Some(id) = clicked {
            self.focus_pane(id);
        }
        active
    }

    /// Dragging the gap between panes changes their split ratio.
    fn pane_dividers(&mut self, ui: &mut Ui, area: Rect, gap: f32) {
        let tab = self.active_tab;
        let dividers = self.tabs[tab]
            .root
            .dividers([area.left(), area.top(), area.width(), area.height()], gap);
        let mut changed = None;
        for d in dividers {
            let [x, y, w, h] = d.gap;
            let gap_rect = Rect::from_min_size(pos2(x, y), vec2(w, h));
            let id = egui::Id::new(("ferrite_pane_divider", tab, &d.path));
            let response = ui.interact(gap_rect.expand(3.0), id, egui::Sense::drag());
            let vertical = d.axis == Axis::Vertical;
            if response.hovered() || response.dragged() {
                ui.ctx().set_cursor_icon(if vertical {
                    egui::CursorIcon::ResizeHorizontal
                } else {
                    egui::CursorIcon::ResizeVertical
                });
                let color = if response.dragged() {
                    theme::ember()
                } else {
                    theme::with_opacity(theme::ember(), 0.5)
                };
                let c = gap_rect.center();
                let line = if vertical {
                    Rect::from_center_size(c, vec2(2.0, h - 16.0))
                } else {
                    Rect::from_center_size(c, vec2(w - 16.0, 2.0))
                };
                ui.painter().rect_filled(line, 1.0, color);
            }
            if response.dragged()
                && let Some(p) = response.interact_pointer_pos()
            {
                let at = if vertical { p.x } else { p.y };
                changed = Some((d.path.clone(), d.ratio_at(at, gap)));
            }
        }
        if let Some((path, ratio)) = changed {
            self.tabs[tab].root.set_ratio(&path, ratio);
        }
    }

    /// Makes `pane` of tab `tab` the focused explorer.
    fn activate(&mut self, tab: usize, pane: PaneId) {
        let current = self.tabs[self.active_tab].focus;
        if (tab, pane) == (self.active_tab, current) {
            return;
        }
        let Some(next) = self.panes.remove(&pane) else {
            return;
        };
        let previous = std::mem::replace(&mut self.explorer, next);
        self.panes.insert(current, previous);
        self.active_tab = tab;
        self.tabs[tab].focus = pane;
        self.after_switch();
    }

    /// Modes tied to the previous pane end; its folder is not a new visit.
    fn after_switch(&mut self) {
        self.rename = None;
        self.hints = None;
        self.pending = None;
        self.skip_visit = true;
        if let Some(term) = &mut self.terminal {
            term.focused = false;
        }
    }

    fn focus_pane(&mut self, pane: PaneId) {
        if self.rename.is_none() {
            self.activate(self.active_tab, pane);
        }
    }

    fn switch_tab(&mut self, tab: usize) {
        if let Some(focus) = self.tabs.get(tab).map(|t| t.focus) {
            self.activate(tab, focus);
        }
    }

    fn new_explorer(&self, dir: PathBuf) -> Explorer {
        let mut ex = Explorer::new(self.workers.sibling(), dir);
        ex.size_bars = self.size_bars;
        ex.widths = ColumnWidths(self.ui_state.columns).clamped();
        ex.hide_extensions = self.ui_state.hide_extensions;
        ex.details = self.ui_state.details;
        ex.tags = Arc::clone(&self.tags);
        ex
    }

    /// Picks up column widths the user changed in any pane, so they are
    /// saved and new panes start with them.
    fn collect_ui_state(&mut self) {
        let explorers = std::iter::once(&mut self.explorer).chain(self.panes.values_mut());
        for ex in explorers {
            if std::mem::take(&mut ex.widths_changed) && self.ui_state.columns != ex.widths.0 {
                self.ui_state.columns = ex.widths.0;
                self.ui_state_dirty = true;
            }
        }
    }

    /// Git status goes stale as files change outside Ferrite: recheck the
    /// focused pane's repository now and then.
    fn refresh_git_every(&mut self, time: f64) {
        const GIT_EVERY_SECS: f64 = 10.0;
        if time - self.git_checked_at >= GIT_EVERY_SECS {
            self.git_checked_at = time;
            if self.explorer.git.is_some() {
                self.explorer.refresh_git();
            }
        }
    }

    fn start_dir(&self) -> PathBuf {
        self.explorer
            .current
            .dir
            .clone()
            .or_else(|| self.home.clone())
            .unwrap_or_default()
    }

    fn new_tab(&mut self) {
        let id = self.next_pane;
        self.next_pane += 1;
        let ex = self.new_explorer(self.start_dir());
        self.panes.insert(id, ex);
        self.tabs.push(Tab::single(id));
        self.timeline_active = false;
        self.activate(self.tabs.len() - 1, id);
    }

    /// Moves tab `i` into a new window: the window opens at the tab's
    /// focused folder and the tab closes here.
    fn detach_tab(&mut self, i: usize) {
        if i >= self.tabs.len() || self.tabs.len() == 1 {
            return;
        }
        self.timeline_active = false;
        self.switch_tab(i);
        let dir = self.start_dir();
        self.close_tab();
        crate::new_window::open(&dir);
    }

    fn close_tab(&mut self) {
        if self.tabs.len() == 1 {
            self.toasts.error("This is the last tab");
            return;
        }
        let closing = self.tabs.remove(self.active_tab);
        for id in closing.root.leaves() {
            self.panes.remove(&id);
        }
        self.active_tab = self.active_tab.min(self.tabs.len() - 1);
        let focus = self.tabs[self.active_tab].focus;
        if let Some(ex) = self.panes.remove(&focus) {
            self.explorer = ex;
        }
        self.after_switch();
    }

    fn cycle_tab(&mut self, step: isize) {
        self.timeline_active = false;
        let n = self.tabs.len() as isize;
        self.switch_tab((self.active_tab as isize + step).rem_euclid(n) as usize);
    }

    fn split(&mut self, axis: Axis) {
        let id = self.next_pane;
        self.next_pane += 1;
        let ex = self.new_explorer(self.start_dir());
        let tab = &mut self.tabs[self.active_tab];
        if tab.root.split(&tab.focus, axis, id) {
            self.panes.insert(id, ex);
            self.timeline_active = false;
            self.activate(self.active_tab, id);
        }
    }

    fn close_pane(&mut self) {
        let tab = &mut self.tabs[self.active_tab];
        let leaves = tab.root.leaves();
        if leaves.len() == 1 {
            if self.tabs.len() > 1 {
                self.close_tab();
            } else {
                self.toasts.error("This is the last pane");
            }
            return;
        }
        let at = leaves.iter().position(|&p| p == tab.focus).unwrap_or(0);
        let next = if at + 1 < leaves.len() {
            leaves[at + 1]
        } else {
            leaves[at - 1]
        };
        tab.root.remove(&tab.focus);
        tab.focus = next;
        if let Some(ex) = self.panes.remove(&next) {
            self.explorer = ex;
        }
        self.after_switch();
    }

    /// The pane after the focused one in the active tab, if split.
    fn other_pane(&self, step: isize) -> Option<PaneId> {
        let tab = &self.tabs[self.active_tab];
        let leaves = tab.root.leaves();
        if leaves.len() < 2 {
            return None;
        }
        let at = leaves.iter().position(|&p| p == tab.focus).unwrap_or(0) as isize;
        Some(leaves[(at + step).rem_euclid(leaves.len() as isize) as usize])
    }

    fn cycle_pane(&mut self, step: isize) {
        if let Some(pane) = self.other_pane(step) {
            self.focus_pane(pane);
        }
    }

    /// Dual-pane copy/move: the targets go to the next pane's folder.
    fn toggle_compare(&mut self) {
        if self.compare_panes {
            self.compare_panes = false;
            for ex in std::iter::once(&mut self.explorer).chain(self.panes.values_mut()) {
                ex.diffs = None;
            }
            return;
        }
        if self.other_pane(1).is_none() {
            self.toasts
                .error("Compare needs two panes: split with Ctrl+\\ first");
            return;
        }
        self.compare_panes = true;
        self.compared_at = f64::NEG_INFINITY;
        self.update_compare(0.0);
    }

    /// Recomputes the differences between the focused pane and the next
    /// one (at most twice a second, or at once after a folder change).
    fn update_compare(&mut self, now: f64) {
        if !self.compare_panes {
            return;
        }
        let Some(other) = self.other_pane(1) else {
            self.toggle_compare();
            return;
        };
        let dirs_match = |ex: &Explorer| matches!((&ex.diffs, &ex.current.dir), (Some((a, _)), Some(b)) if a == b);
        let fresh = dirs_match(&self.explorer) && self.panes.get(&other).is_some_and(dirs_match);
        if fresh && now - self.compared_at < 0.5 {
            return;
        }
        self.compared_at = now;
        let Some(theirs) = self.panes.get(&other) else {
            return;
        };
        let (Some(left_dir), Some(right_dir)) = (
            self.explorer.current.dir.clone(),
            theirs.current.dir.clone(),
        ) else {
            return;
        };
        let (left, right) =
            ferrite_core::compare::compare(&self.explorer.current.entries, &theirs.current.entries);
        // Other panes keep no stale marks from an earlier pairing.
        for ex in self.panes.values_mut() {
            ex.diffs = None;
        }
        self.explorer.diffs = Some((left_dir, Arc::new(left)));
        if let Some(theirs) = self.panes.get_mut(&other) {
            theirs.diffs = Some((right_dir, Arc::new(right)));
        }
    }

    /// "Compare: 3 only here · 1 newer · ..." for the status bar.
    fn compare_status(&self) -> Option<String> {
        use ferrite_core::compare::Diff;
        let (_, diffs) = self
            .explorer
            .diffs
            .as_ref()
            .filter(|_| self.compare_panes)?;
        let count = |d: Diff| diffs.values().filter(|&&x| x == d).count();
        let parts: Vec<String> = [
            (Diff::OnlyHere, "only here"),
            (Diff::Newer, "newer"),
            (Diff::Older, "older"),
            (Diff::Different, "different"),
        ]
        .iter()
        .filter_map(|&(d, label)| Some((count(d), label)).filter(|(n, _)| *n > 0))
        .map(|(n, label)| format!("{n} {label}"))
        .collect();
        Some(if parts.is_empty() {
            "Compare: same as the other pane".to_owned()
        } else {
            format!("Compare: {}", parts.join(" · "))
        })
    }

    /// Copies what is only here, or newer here, to the other pane
    /// (an older file of the same name there raises the clash dialog).
    fn copy_differences(&mut self) {
        use ferrite_core::compare::Diff;
        if !self.compare_panes {
            self.toggle_compare();
        }
        let Some(dest) = self.other_pane(1).and_then(|p| self.pane_dir(p)) else {
            return;
        };
        let (Some(dir), Some((_, diffs))) = (&self.explorer.current.dir, &self.explorer.diffs)
        else {
            return;
        };
        let mut sources: Vec<PathBuf> = diffs
            .iter()
            .filter(|(_, d)| matches!(d, Diff::OnlyHere | Diff::Newer))
            .map(|(name, _)| dir.join(name))
            // The other pane may show a folder inside this one.
            .filter(|p| !dest.starts_with(p))
            .collect();
        sources.sort();
        if sources.is_empty() {
            self.toasts
                .info("Nothing here is missing or newer in the other pane");
            return;
        }
        self.file_ops.request(Request::Transfer {
            sources,
            dest,
            copy: true,
        });
    }

    fn transfer_to_pane(&mut self, copy: bool) {
        let Some(dest) = self.other_pane(1).and_then(|p| self.pane_dir(p)) else {
            self.toasts
                .error("There is no other pane: split with Ctrl+\\ first");
            return;
        };
        let sources = self.explorer.targets();
        if sources.is_empty() {
            return;
        }
        self.explorer.exit_visual();
        self.file_ops.request(Request::Transfer {
            sources,
            dest,
            copy,
        });
    }

    // -- Terminal ------------------------------------------------------------

    /// Ctrl+T: open and focus the terminal; again to close it. When it is
    /// open but the explorer has focus, Ctrl+T focuses it.
    fn toggle_terminal(&mut self) {
        match (&mut self.terminal, self.terminal_open) {
            (Some(term), true) if term.focused => {
                term.focused = false;
                self.terminal_open = false;
            }
            (Some(term), _) => {
                term.focused = true;
                self.terminal_open = true;
            }
            (None, _) => {
                let dir = match &self.home {
                    Some(home) if self.explorer.is_remote() => home.clone(),
                    _ => self.start_dir(),
                };
                let waker = self.workers.waker();
                match Terminal::spawn(&dir, move || waker()) {
                    Ok(term) => {
                        self.terminal = Some(term);
                        self.terminal_open = true;
                    }
                    Err(err) => self
                        .toasts
                        .error(format!("Could not start the terminal: {err}")),
                }
            }
        }
    }

    // -- Workspaces ----------------------------------------------------------

    /// The current tabs and panes as a workspace named `name`.
    pub fn snapshot(&self, name: &str) -> Workspace {
        let fallback = self.start_dir();
        let tabs = self
            .tabs
            .iter()
            .map(|tab| {
                let panes = tab.root.map(&mut |&id| {
                    self.pane_dir(id)
                        .unwrap_or_else(|| fallback.clone())
                        .to_string_lossy()
                        .into_owned()
                });
                let focus = tab
                    .root
                    .leaves()
                    .iter()
                    .position(|&p| p == tab.focus)
                    .unwrap_or(0);
                TabLayout { panes, focus }
            })
            .collect();
        Workspace {
            name: name.to_owned(),
            tabs,
            active_tab: self.active_tab,
        }
    }

    /// Replaces all tabs and panes with `workspace`'s.
    pub fn restore(&mut self, workspace: &Workspace) {
        let mut panes = BTreeMap::new();
        let mut tabs = Vec::new();
        let mut next = self.next_pane;
        for layout in &workspace.tabs {
            let root = layout.panes.map(&mut |path: &String| {
                let id = next;
                next += 1;
                panes.insert(id, self.new_explorer(PathBuf::from(path)));
                id
            });
            let leaves = root.leaves();
            let focus = *leaves.get(layout.focus).unwrap_or(&leaves[0]);
            tabs.push(Tab { root, focus });
        }
        if tabs.is_empty() {
            return;
        }
        self.next_pane = next;
        self.active_tab = workspace.active_tab.min(tabs.len() - 1);
        if let Some(ex) = panes.remove(&tabs[self.active_tab].focus) {
            self.explorer = ex;
        }
        self.panes = panes;
        self.tabs = tabs;
        self.zones.clear();
        self.timeline_active = false;
        self.after_switch();
        self.skip_visit = false;
    }

    fn restore_slot(&mut self, slot: usize) {
        match self.workspaces.slot(slot).cloned() {
            Some(workspace) => {
                self.restore(&workspace);
                self.toasts.info(format!(
                    "Restored workspace \u{201c}{}\u{201d}",
                    workspace.name
                ));
            }
            None => self.toasts.error(format!(
                "No workspace in slot {slot}: save one with Ctrl+Shift+S"
            )),
        }
    }

    fn prompt_workspace_name(&mut self) {
        let name = format!("Workspace {}", self.workspaces.list.len() + 1);
        self.renaming_workspace = None;
        self.prompt = Some(Prompt::new(
            "Name this workspace…",
            name,
            "Enter saves the tabs and panes · a known name is replaced".to_owned(),
        ));
    }

    /// Saves the current layout as `name` and writes `workspaces.toml`.
    pub fn save_workspace(&mut self, name: &str) {
        let slot = self.workspaces.save(self.snapshot(name));
        let key = if slot <= 9 {
            format!(" (Ctrl+{slot})")
        } else {
            String::new()
        };
        self.toasts
            .info(format!("Saved workspace \u{201c}{name}\u{201d}{key}"));
        self.write_workspaces();
    }

    fn write_workspaces(&mut self) {
        if let Some(path) = self.workspaces_file.clone() {
            let bytes = self.workspaces.to_toml().into_bytes();
            drop(self.workers.submit(Command::WriteFile { path, bytes }));
        }
    }

    fn open_workspace_picker(&mut self) {
        if self.workspaces.list.is_empty() {
            self.toasts
                .error("No saved workspaces yet: save one with Ctrl+Shift+S");
            return;
        }
        self.deleted_workspace = None;
        self.workspace_picker = Some(Picker::new(
            "Open a workspace…  F2 rename · Del delete · Alt+\u{2191}\u{2193} move",
        ));
    }

    fn workspace_items(&self) -> Vec<(usize, String)> {
        self.workspaces
            .list
            .iter()
            .enumerate()
            .map(|(i, w)| (i + 1, w.name.clone()))
            .collect()
    }

    fn confirm_ui(&mut self, ctx: &Context, screen: Rect) {
        let Some((view, _)) = &mut self.confirm else {
            return;
        };
        match view.ui(ctx, screen) {
            confirm::Outcome::Open => {}
            confirm::Outcome::No => self.confirm = None,
            confirm::Outcome::Yes => {
                if let (Some((_, items)), Some(t)) = (self.confirm.take(), &mut self.timeline) {
                    t.run_bin(items, false);
                }
            }
        }
    }

    /// Asks before deleting Recycle Bin `items` for good.
    fn confirm_purge(&mut self, items: Vec<ferrite_core::bin::Item>) {
        if items.is_empty() {
            self.toasts.info("The Recycle Bin is empty");
            return;
        }
        let size: u64 = items.iter().filter_map(|i| i.size).sum();
        let title = match items.as_slice() {
            [one] => format!("Delete “{}” for good?", one.name),
            _ => format!(
                "Delete {} for good?",
                format_count(items.len(), "item", "items")
            ),
        };
        let detail = format!(
            "  {} will be gone from the Recycle Bin. This can't be undone.",
            format_size(size)
        );
        self.confirm = Some((Confirm::new(title, detail), items));
    }

    /// Takes Recycle Bin listings and job results.
    fn pump_bin(&mut self) {
        let Some(t) = &mut self.timeline else {
            return;
        };
        let done = t.pump_bin();
        let ready = t.is_bin() && t.loaded && !t.bin_busy();
        let all = t.bin_items().to_vec();
        match done {
            Some(Ok(text)) => self.toasts.info(text),
            Some(Err(text)) => self.toasts.error(text),
            None => {}
        }
        if ready && std::mem::take(&mut self.empty_bin_when_loaded) {
            self.confirm_purge(all);
        }
    }

    /// Opens the right-click menu a pane asked for, draws it, and does
    /// what was picked.
    fn context_menu_ui(&mut self, ctx: &Context, screen: Rect) {
        self.pump_shell_menu();
        if let Some((pos, on_items)) = self.explorer.menu_request.take() {
            self.open_context_menu(pos, on_items);
        }
        for pane in self.panes.values_mut() {
            pane.menu_request = None;
        }
        let Some(menu) = &mut self.context_menu else {
            return;
        };
        let on_items = menu.on_items;
        match menu.ui(ctx, screen, &self.keymap) {
            context_menu::Outcome::Open => {}
            context_menu::Outcome::Close => self.context_menu = None,
            context_menu::Outcome::Run(action) => {
                self.context_menu = None;
                if action == Action::Properties && !on_items {
                    if let Some(dir) = self.explorer.current.dir.clone() {
                        let waker = self.workers.waker();
                        self.properties = Some(PropertiesView::new(vec![dir], waker));
                    }
                } else {
                    self.dispatch(action);
                }
            }
            context_menu::Outcome::Plugin(id) => {
                self.context_menu = None;
                self.run_plugin(&id);
            }
            context_menu::Outcome::More => {
                self.context_menu = None;
                let targets = if on_items {
                    self.explorer.targets()
                } else {
                    self.explorer.current.dir.clone().into_iter().collect()
                };
                self.open_shell_menu(targets);
            }
        }
    }

    fn open_context_menu(&mut self, pos: egui::Pos2, on_items: bool) {
        let archive = on_items
            && self
                .explorer
                .current
                .selected_entry()
                .is_some_and(|e| ferrite_core::archive::format_of(&e.name).is_some());
        // Plugin commands with a `when` filter that fits the selection.
        let plugins = if on_items {
            self.plugin_commands_for_selection(true)
        } else {
            Vec::new()
        };
        let mut menu = ContextMenu::new(pos, on_items, archive).with_plugins(plugins);
        // Cloud actions only for cloud files.
        let cloud = on_items
            && self
                .explorer
                .current
                .selected_entry()
                .is_some_and(|e| e.cloud != ferrite_core::cloud::Cloud::None);
        if !cloud {
            menu.entries.retain(|e| {
                !matches!(
                    e,
                    context_menu::Entry::Action(Action::KeepOnDevice | Action::FreeUpSpace)
                )
            });
        }
        if self.explorer.is_remote() {
            menu.entries.retain(|e| match e {
                context_menu::Entry::Action(action) => action.works_remotely(),
                context_menu::Entry::More => false,
                _ => true,
            });
        }
        self.context_menu = Some(menu);
    }

    /// Shift+F10: the menu under the selected row.
    fn context_menu_from_keys(&mut self) {
        let selected = self.explorer.current.selected;
        let pos = self
            .explorer
            .visible
            .iter()
            .find(|r| r.role == ColumnRole::Current && Some(r.index) == selected)
            .map(|r| egui::pos2(r.rect.left() + 48.0, r.rect.bottom() - 6.0));
        match pos {
            Some(pos) => self.open_context_menu(pos, true),
            None => self.open_context_menu(egui::pos2(200.0, 200.0), false),
        }
    }

    fn open_shell_menu(&mut self, targets: Vec<PathBuf>) {
        if targets.is_empty() || self.shell_menu.is_some() {
            return;
        }
        let (tx, rx) = crossbeam_channel::bounded(1);
        if cfg!(test) {
            // Tests never pop up a real menu.
            drop(tx);
            self.shell_menu = Some(rx);
            return;
        }
        let waker = self.workers.waker();
        let spawned = std::thread::Builder::new()
            .name("ferrite-shell-menu".into())
            .spawn(move || {
                let _ = tx.send(ferrite_core::shell_menu::show(&targets));
                waker();
            });
        match spawned {
            Ok(_) => self.shell_menu = Some(rx),
            Err(err) => self.toasts.error(format!("Could not show the menu: {err}")),
        }
    }

    fn pump_shell_menu(&mut self) {
        use ferrite_core::shell_menu::Picked;
        let Some(result) = self.shell_menu.as_ref().and_then(|rx| rx.try_recv().ok()) else {
            return;
        };
        self.shell_menu = None;
        match result {
            Ok(Picked::Verb(verb)) if verb == "delete" => self.dispatch(Action::Trash),
            Ok(Picked::Verb(verb)) if verb == "rename" => self.dispatch(Action::Rename),
            Ok(_) => {}
            Err(err) => self.toasts.error(format!("Windows menu: {err}")),
        }
    }

    fn properties_ui(&mut self, ctx: &Context, screen: Rect) {
        let Some(view) = &mut self.properties else {
            return;
        };
        match view.ui(ctx, screen) {
            properties_view::Outcome::Open => {}
            properties_view::Outcome::Close => self.properties = None,
            properties_view::Outcome::Run(ops) => self.file_ops.request(Request::Run {
                ops,
                label: None,
                select: None,
            }),
            properties_view::Outcome::SystemDialog(path) => {
                self.properties = None;
                self.launch(Launch::Properties, vec![path]);
            }
        }
    }

    fn versions_ui(&mut self, ctx: &Context, screen: Rect) {
        let Some(view) = &mut self.versions else {
            return;
        };
        match view.ui(ctx, screen) {
            versions_view::Outcome::Open => {}
            versions_view::Outcome::Close => self.versions = None,
            versions_view::Outcome::Run { ops, label, select } => {
                self.versions = None;
                self.file_ops.request(Request::Run {
                    ops,
                    label: Some(label),
                    select: Some(select),
                });
            }
        }
    }

    /// Scans the whole drive at `root` and shows its disk map.
    fn analyze_drive(&mut self, root: PathBuf, admin: bool) {
        self.drives = None;
        self.close_timeline();
        if let Some(index) = &mut self.index {
            index.scan(&root, admin);
            // Ask again: the scan answers from here on.
            self.sizes_for = None;
            self.nested_map = NestedMap::default();
        }
        self.explorer.navigate_to(root, None);
        self.disk_map_active = true;
    }

    fn drives_ui(&mut self, ctx: &Context, screen: Rect) {
        let Some(view) = &mut self.drives else {
            return;
        };
        match view.ui(ctx, screen) {
            drives_view::Outcome::Open => {}
            drives_view::Outcome::Close => self.drives = None,
            drives_view::Outcome::Browse(root) => {
                self.drives = None;
                self.close_timeline();
                self.disk_map_active = false;
                self.explorer.navigate_to(root, None);
            }
            drives_view::Outcome::Analyze { root, admin } => self.analyze_drive(root, admin),
            drives_view::Outcome::Eject(root) => self.eject(root),
            drives_view::Outcome::Properties(root) => {
                self.launch(Launch::Properties, vec![root]);
            }
            drives_view::Outcome::Format(root) => {
                self.drives = None;
                self.launch(Launch::Format, vec![root]);
            }
        }
    }

    /// Asks what to do with names a copy or move would clash with.
    fn conflict_ui(&mut self, ctx: &Context, screen: Rect) {
        let Some(conflict) = self.file_ops.conflict() else {
            return;
        };
        match self.conflict_view.ui(ctx, screen, conflict) {
            conflict_view::Outcome::Open => return,
            conflict_view::Outcome::Cancel => {
                self.file_ops.cancel_conflict();
                self.toasts.info("Cancelled: nothing was copied or moved");
            }
            conflict_view::Outcome::Choose { choice, all } => {
                self.file_ops.resolve(choice, all);
            }
        }
        if self.file_ops.conflict().is_none() {
            self.conflict_view = ConflictView::default();
        }
        ctx.request_repaint();
    }

    /// Asks what to do with a copy or move the last run did not finish.
    fn recovery_ui(&mut self, ctx: &Context, screen: Rect) {
        let Some(job) = self.file_ops.interrupted() else {
            return;
        };
        if let Some(choice) = self.recovery_view.ui(ctx, screen, &job) {
            self.file_ops.recover(choice);
            self.recovery_view = RecoveryView::default();
            ctx.request_repaint();
        }
    }

    /// Keeps crash journals of copies and moves in `dir`, and looks for
    /// ones an earlier run left there.
    pub fn set_journal_dir(&mut self, dir: PathBuf) {
        self.workers.journal_dir = Some(dir);
        drop(
            self.workers
                .submit(crate::workers::Command::FindInterrupted),
        );
    }

    fn checksum_ui(&mut self, ctx: &Context, screen: Rect) {
        if let Some(view) = &mut self.checksum
            && let checksum_view::Outcome::Close = view.ui(ctx, screen)
        {
            self.checksum = None;
        }
    }

    fn workspace_ui(&mut self, ctx: &Context, screen: Rect) {
        if let Some(prompt) = &mut self.prompt {
            match prompt.ui(ctx, screen) {
                prompt::Outcome::Open => {}
                prompt::Outcome::Close => {
                    self.prompt = None;
                    self.renaming_workspace = None;
                    self.filtering_largest = false;
                    self.export_csv = None;
                    self.extract_to = None;
                }
                prompt::Outcome::Submit(name) => {
                    self.prompt = None;
                    if let Some(text) = self.export_csv.take() {
                        self.write_csv(&name, text);
                        return;
                    }
                    if let Some(sources) = self.extract_to.take() {
                        self.extract_into(sources, PathBuf::from(name));
                        return;
                    }
                    if std::mem::take(&mut self.filtering_largest) {
                        self.filter_largest(&name);
                        return;
                    }
                    match self.renaming_workspace.take() {
                        Some(slot) => self.rename_workspace(slot, &name),
                        None => self.save_workspace(&name),
                    }
                }
            }
            return;
        }
        if self.workspace_picker.is_none() {
            return;
        }
        self.workspace_keys(ctx);
        let items = self.workspace_items();
        let Some(picker) = &mut self.workspace_picker else {
            return;
        };
        let detail = |slot: &usize| (*slot <= 9).then(|| format!("Ctrl+{slot}"));
        match picker.ui(ctx, screen, &items, detail) {
            PickerOutcome::Open => {}
            PickerOutcome::Close => self.workspace_picker = None,
            PickerOutcome::Run(slot) => {
                self.workspace_picker = None;
                self.restore_slot(slot);
            }
        }
    }

    /// F2, Delete, Alt+Up/Down and Ctrl+Z in the workspace picker.
    fn workspace_keys(&mut self, ctx: &Context) {
        let (rename, delete, up, down, undo) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::F2),
                i.consume_key(Modifiers::NONE, Key::Delete),
                i.consume_key(Modifiers::ALT, Key::ArrowUp),
                i.consume_key(Modifiers::ALT, Key::ArrowDown),
                i.consume_key(Modifiers::COMMAND, Key::Z),
            )
        });
        let items = self.workspace_items();
        let current = self
            .workspace_picker
            .as_mut()
            .and_then(|p| p.current(&items));
        if undo {
            self.undo_workspace_delete();
        }
        let Some(slot) = current else {
            return;
        };
        if rename {
            self.renaming_workspace = Some(slot);
            self.prompt = Some(Prompt::new(
                "Rename this workspace…",
                self.workspaces.list[slot - 1].name.clone(),
                "Enter renames · Esc keeps the name".to_owned(),
            ));
        } else if delete {
            self.delete_workspace(slot);
        } else if up || down {
            self.move_workspace(slot, up);
        }
    }

    fn rename_workspace(&mut self, slot: usize, name: &str) {
        match self.workspaces.rename(slot, name) {
            Ok(()) => {
                self.toasts.info(format!(
                    "Renamed workspace to \u{201c}{}\u{201d}",
                    name.trim()
                ));
                self.write_workspaces();
            }
            Err(e) => self.toasts.error(e),
        }
    }

    fn delete_workspace(&mut self, slot: usize) {
        let Some(gone) = self.workspaces.take(slot) else {
            return;
        };
        self.toasts.info(format!(
            "Deleted workspace \u{201c}{}\u{201d} · Ctrl+Z brings it back",
            gone.name
        ));
        self.deleted_workspace = Some((slot, gone));
        self.write_workspaces();
    }

    fn undo_workspace_delete(&mut self) {
        let Some((slot, workspace)) = self.deleted_workspace.take() else {
            return;
        };
        let name = workspace.name.clone();
        let slot = self.workspaces.put(slot, workspace);
        self.toasts
            .info(format!("Undone: workspace \u{201c}{name}\u{201d} is back"));
        self.write_workspaces();
        let items = self.workspace_items();
        if let Some(picker) = &mut self.workspace_picker {
            picker.select(&items, &slot);
        }
    }

    fn move_workspace(&mut self, slot: usize, up: bool) {
        let Some(to) = self.workspaces.shift(slot, up) else {
            return;
        };
        self.write_workspaces();
        let items = self.workspace_items();
        if let Some(picker) = &mut self.workspace_picker {
            picker.select(&items, &to);
        }
    }

    /// Mirrors state into the title, path and status bars.
    fn sync_shell(&mut self) {
        if self.explorer.current.dir != self.shown_dir {
            self.apply_folder_view();
        }
        let current = &self.explorer.current;
        if current.dir != self.shown_dir {
            self.shown_dir = current.dir.clone();
            self.disk_map_active &= !self.explorer.is_remote();
            if let (false, Some(dir)) = (std::mem::take(&mut self.skip_visit), &current.dir) {
                self.frecency.visit(&dir.to_string_lossy(), now_secs());
                self.frecency_dirty = true;
            }
            let crumbs = current
                .dir
                .as_deref()
                .map(|d| ferrite_core::paths::breadcrumb(d, self.home.as_deref()))
                .unwrap_or_default();
            self.shell.breadcrumb = crumbs;
        }
        self.shell.tabs = (0..self.tabs.len()).map(|i| self.tab_title(i)).collect();
        if let Some(timeline) = &self.timeline {
            self.shell.tabs.push(timeline.title().to_owned());
        }
        self.shell.active_tab = if self.timeline_active && self.timeline.is_some() {
            self.tabs.len()
        } else {
            self.active_tab
        };
        self.shell.mode = if self.explorer.is_visual() {
            Mode::Visual
        } else {
            Mode::Normal
        };
        self.shell.path_editing = self.path_edit.is_some();
        self.shell.toolbar = self.ui_state.toolbar;
        self.shell.path_extra = self.explorer.git.as_ref().and_then(|g| g.summary());
        self.shell.path_extra_dim = self.explorer.git.as_ref().and_then(|g| g.guessed());
        self.shell.busy = self.explorer.is_busy() || self.file_ops.is_busy();

        let (chosen, chosen_bytes) = self.explorer.chosen_summary();
        let mut count = match current.filter() {
            Some(_) => format!(
                "{} of {}",
                crate::i18n::count(current.entries.len(), "match", "match", "matches"),
                crate::i18n::count(current.total(), "item", "item", "items")
            ),
            None => crate::i18n::count(current.entries.len(), "item", "item", "items"),
        };
        if current.hidden > 0 {
            count.push_str(&format!(" ({} hidden)", current.hidden));
        }
        if chosen > 1 {
            count = format!(
                "{} of {} selected · {}",
                group_thousands(chosen),
                crate::i18n::count(current.entries.len(), "item", "item", "items"),
                format_size(chosen_bytes)
            );
        }
        self.shell.status = if let (true, Some(t)) = (self.timeline_active, &self.timeline) {
            t.status()
        } else if self.disk_map_active {
            "Disk map   ·   click a folder to zoom in   ·   click a file type to highlight it   ·   h up   ·   Esc closes".to_owned()
        } else if self.rename.is_some() {
            "Bulk rename   ·   :w or Ctrl+S applies   ·   Esc, :q cancels".to_owned()
        } else if self.file_ops.conflict().is_some() {
            "Name clash   ·   O overwrite   ·   S skip   ·   K keep both   ·   A all   ·   Esc cancels"
                .to_owned()
        } else if let Some(status) = self.file_ops.status() {
            status
        } else if self.file_ops.is_busy() {
            "Working…".to_owned()
        } else if self.inline_rename.is_some() {
            "Rename   ·   Enter applies   ·   Tab / Shift+Tab next / previous   ·   Esc cancels"
                .to_owned()
        } else if self.hints.is_some() {
            "Type a hint label to jump   ·   Esc cancels".to_owned()
        } else if let Some(query) = &self.filtering {
            format!("Filter: {query}   ·   {count}   ·   Enter keeps   ·   Esc clears")
        } else if let Some(p) = self.pending {
            match p {
                Pending::SetMark => "Set mark: press a letter   ·   Esc cancels".to_owned(),
                Pending::JumpToMark => self.marks_hint(),
                Pending::Tag => {
                    let tags: Vec<String> = theme::tag_styles()
                        .iter()
                        .map(|t| format!("{} {}", t.key, t.name))
                        .collect();
                    format!("Tag: {}   x clear   \u{b7}   Esc cancels", tags.join("   "))
                }
                Pending::Sort => "Sort by: n name   s size   m modified   t type   r reverse   ·   again reverses   ·   Esc cancels".to_owned(),
            }
        } else if let Some(range) = self.explorer.visual_range() {
            format!("{count}   ·   {} selected", range.count())
        } else if let Some(compare) = self.compare_status() {
            format!("{count}   ·   {compare}   ·   + only here  ↑ newer  ↓ older  ~ different")
        } else {
            match &current.status {
                ColumnStatus::Loading => "Loading…".to_owned(),
                ColumnStatus::Streaming => format!("{count} so far…"),
                ColumnStatus::Failed(err) => format!("Can't read this folder: {err}"),
                ColumnStatus::Ready | ColumnStatus::Unused => {
                    let sort = self.ui_state.sort;
                    if sort.is_default() {
                        format!(
                            "{count}   ·   {}",
                            crate::i18n::tr("status.hints", "Ctrl+K commands   f jump   / search")
                        )
                    } else {
                        format!(
                            "{count}   ·   {}: {}   ·   {}",
                            crate::i18n::tr("status.sort", "sort"),
                            sort.label(),
                            crate::i18n::tr("status.hints_sorted", "Ctrl+K commands   / search")
                        )
                    }
                }
            }
        };
    }

    #[cfg(test)]
    pub(crate) fn settle(&mut self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            self.pump();
            let panes_busy = self.panes.values().any(Explorer::is_busy);
            // A clash dialog waits for the user, not for work.
            let ops_busy = self.file_ops.is_busy() && self.file_ops.conflict().is_none();
            if !self.explorer.is_busy() && !panes_busy && !ops_busy {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

/// The archive a path leads into, judged by names only (no disk access):
/// the nearest ancestor (or the path itself) named like an archive.
fn archive_ancestor(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|a| ferrite_core::archive::is_archive(a))
        .map(Path::to_path_buf)
}

/// `pack.tar.gz` -> `pack`: the folder name to extract an archive into.
fn archive_stem(archive: &Path) -> String {
    let name = archive
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let lower = name.to_lowercase();
    for ext in [".tar.gz", ".tgz", ".tar"] {
        if lower.ends_with(ext) {
            return name[..name.len() - ext.len()].to_owned();
        }
    }
    archive
        .file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or(name)
}

/// The strip above a split pane: its folder, in ember when focused.
fn pane_header(ui: &Ui, rect: Rect, label: &str, focused: bool) {
    let header = Rect::from_min_size(rect.min, vec2(rect.width(), theme::PANE_HEADER_HEIGHT));
    let painter = ui.painter();
    painter.rect_filled(
        header,
        egui::CornerRadius {
            nw: theme::CHIP_RADIUS,
            ne: theme::CHIP_RADIUS,
            sw: 0,
            se: 0,
        },
        theme::bar(),
    );
    let color = if focused {
        theme::ember()
    } else {
        theme::text_dim()
    };
    let job = view::single_line(
        label.to_owned(),
        theme::mono_font(theme::STATUS_FONT_SIZE),
        color,
        header.width() - 24.0,
    );
    let galley = painter.layout_job(job);
    let pos = pos2(
        header.left() + 12.0,
        header.center().y - galley.size().y / 2.0,
    );
    painter.galley(pos, galley, color);
}

/// In the grid view, Left / Right (and `h` / `l` unless letters type
/// ahead) move between cells instead of leaving or opening the folder.
fn grid_arrows(input: &mut egui::InputState, letters: bool) -> Vec<Action> {
    let mut keys = vec![
        (egui::Key::ArrowLeft, Action::MoveLeft),
        (egui::Key::ArrowRight, Action::MoveRight),
    ];
    if letters {
        keys.extend([
            (egui::Key::H, Action::MoveLeft),
            (egui::Key::L, Action::MoveRight),
        ]);
    }
    let mut actions = Vec::new();
    for (key, action) in keys {
        let presses = input.count_and_consume_key(egui::Modifiers::NONE, key);
        actions.extend(std::iter::repeat_n(action, presses));
    }
    actions
}

/// Registry work behind [`FerriteApp::set_default_manager`].
#[cfg(windows)]
fn default_manager(ferrite: bool) -> Result<String, String> {
    let registry = ferrite_core::default_manager::Registry::user();
    if ferrite {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        registry.make_default(&exe)?;
        Ok("Folders and Win+E now open in Ferrite".into())
    } else {
        registry.restore()?;
        Ok("File Explorer is the default file manager again".into())
    }
}

#[cfg(not(windows))]
fn default_manager(_ferrite: bool) -> Result<String, String> {
    Err("only on Windows".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{perf, terminal};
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
    fn a_server_folder_browses_previews_copies_and_opens_copies() {
        let (tmp, trash, _) = app_with_trash();
        let served = tmp.path().join("served");
        fs::create_dir_all(served.join("srv/docs")).unwrap();
        fs::write(served.join("srv/hello.txt"), "hello from afar").unwrap();
        let root = remote::testing::serve("ui-test", &served);
        let workers = Workers::new(|| {}).with_trash(ferrite_core::ops::FolderTrash {
            dir: trash.path().to_path_buf(),
        });
        let mut app =
            FerriteApp::with_workers(workers, root.join("srv"), Some(tmp.path().to_path_buf()));
        app.settle();
        assert_eq!(names(&app), ["docs", "hello.txt"]);
        // The parent column is the top of the server; there is nothing above.
        assert!(app.explorer.go_up());
        app.settle();
        assert_eq!(app.explorer.current.dir.as_deref(), Some(&*root));
        assert!(!app.explorer.go_up());
        app.explorer.open();
        app.settle();
        app.explorer
            .navigate_to(root.join("srv"), Some("hello.txt".into()));
        app.settle();
        let preview = app.explorer.preview.as_ref().unwrap();
        let shown = format!("{:?}", preview.content);
        assert!(shown.contains("hello from afar"), "{shown}");
        frames(&mut app, 2);
        assert_eq!(app.shell.breadcrumb, ["sftp://ui-test", "srv"]);

        // Copied to this computer, and undone.
        app.dispatch(Action::Copy);
        app.explorer.navigate_to(tmp.path().to_path_buf(), None);
        app.settle();
        app.dispatch(Action::Paste);
        app.settle();
        let copied = tmp.path().join("hello.txt");
        assert_eq!(fs::read_to_string(&copied).unwrap(), "hello from afar");
        app.dispatch(Action::Undo);
        app.settle();
        assert!(!copied.exists());

        // Opening it hands a read-only copy to its app.
        app.explorer
            .navigate_to(root.join("srv"), Some("hello.txt".into()));
        app.settle();
        app.dispatch(Action::Open);
        app.settle();
        let (_, opened) = app.launcher.log.lock().unwrap().pop().unwrap();
        assert!(!remote::is_remote(&opened) && opened.ends_with("hello.txt"));
        assert_eq!(fs::read_to_string(&opened).unwrap(), "hello from afar");
        let _ = fs::remove_dir_all(opened.parent().unwrap());

        // What needs a local path says so.
        app.dispatch(Action::Checksum);
        assert!(app.checksum.is_none());
        app.dispatch(Action::Trash);
        app.settle();
        assert_eq!(names(&app), ["docs"]);
        app.dispatch(Action::Undo);
        app.settle();
        assert_eq!(names(&app), ["docs", "hello.txt"]);
    }

    #[test]
    fn list_view_groups_sorts_from_headers_and_is_remembered() {
        let tmp = tree();
        fs::write(tmp.path().join("alpha/a.txt"), "x").unwrap();
        let mut app = app_at(tmp.path());
        app.dispatch(Action::GroupByType);
        assert_eq!(app.explorer.view, ViewMode::List);
        app.settle();
        let groups = app.explorer.current_groups().expect("groups");
        assert_eq!(groups.rows(), app.explorer.current.entries.len() + 2);
        // Render the list (headers, group rows) once.
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 800.0),
            )),
            ..Default::default()
        };
        let _ = ctx.run_ui(input, |ui| app.ui(ui));
        // A header click sorts through the app (saved in ui.toml).
        app.explorer.header_sort = Some(SortKey::Modified);
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| app.ui(ui));
        assert_eq!(app.ui_state.sort.key, SortKey::Modified);
        // Subfolders inherit the view; the columns view is back elsewhere.
        app.explorer.navigate_to(tmp.path().join("alpha"), None);
        app.settle();
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| app.ui(ui));
        assert_eq!(
            (app.explorer.view, app.explorer.group),
            (ViewMode::List, GroupBy::Type)
        );
        app.dispatch(Action::ViewColumns);
        assert!(app.explorer.current_groups().is_none());
        assert_eq!(app.explorer.view, ViewMode::Columns);
    }

    #[test]
    fn send_to_copies_and_makes_desktop_shortcuts() {
        let tmp = tree();
        let home = tempfile::tempdir().unwrap();
        fs::create_dir(home.path().join("Desktop")).unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        // Undo trashes the shortcut: into a temp folder, not the real bin.
        let trash_dir = tempfile::tempdir().unwrap();
        let workers = Workers::new(|| {}).with_trash(ferrite_core::ops::FolderTrash {
            dir: trash_dir.path().to_path_buf(),
        });
        let mut app = FerriteApp::with_workers(
            workers,
            tmp.path().to_path_buf(),
            Some(home.path().to_path_buf()),
        );
        app.settle();
        app.explorer.perform(Action::Last); // readme.md
        app.send(crate::send_to::Target::CopyTo(
            elsewhere.path().to_path_buf(),
        ));
        app.settle();
        assert!(elsewhere.path().join("readme.md").is_file());
        app.send(crate::send_to::Target::DesktopShortcut);
        app.settle();
        let made: Vec<_> = fs::read_dir(home.path().join("Desktop"))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(made.len(), 1, "one shortcut on the desktop");
        // Sending is undoable.
        app.dispatch(Action::Undo);
        app.settle();
        assert_eq!(
            fs::read_dir(home.path().join("Desktop")).unwrap().count(),
            0
        );
    }

    #[test]
    fn grid_view_moves_by_rows_and_cells_and_shows_every_cell() {
        let tmp = tempfile::tempdir().unwrap();
        for n in 0..9 {
            fs::write(tmp.path().join(format!("f{n}.txt")), "x").unwrap();
        }
        let mut app = app_at(tmp.path());
        app.dispatch(Action::ViewGrid);
        assert_eq!(app.explorer.view, ViewMode::Grid);
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let frame = |app: &mut FerriteApp, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1400.0, 900.0),
                )),
                events,
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| app.ui(ui));
        };
        frame(&mut app, vec![]);
        let cols = app.explorer.grid_cols;
        assert!(cols >= 3, "{cols} cells a row");
        assert_eq!(app.explorer.visible.len(), 9, "hint labels for every cell");
        app.explorer.perform(Action::First);
        app.dispatch(Action::MoveDown);
        assert_eq!(app.explorer.current.selected, Some(cols));
        let right = egui::Event::Key {
            key: Key::ArrowRight,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        frame(&mut app, vec![right]);
        assert_eq!(app.explorer.current.selected, Some(cols + 1));
        assert_eq!(app.explorer.current.dir.as_deref(), Some(tmp.path()));
        app.dispatch(Action::ViewGrid);
        assert_eq!(app.explorer.view, ViewMode::Columns);
    }

    #[cfg(windows)]
    #[test]
    fn system_icons_can_be_turned_off_and_are_remembered() {
        let tmp = tree();
        let mut app = app_at(tmp.path());
        app.set_ui_state(UiState::default(), None);
        assert!(crate::sys_icons::enabled());
        app.dispatch(Action::ToggleSystemIcons);
        assert!(app.ui_state.themed_icons && app.ui_state_dirty);
        assert!(!crate::sys_icons::enabled());
    }

    #[test]
    fn later_launches_open_in_new_tabs() {
        let tmp = tree();
        let mut app = app_at(tmp.path());
        let (tx, rx) = crossbeam_channel::unbounded();
        app.set_launch_requests(rx);
        let line = format!("\t{}", tmp.path().join("beta").display());
        tx.send(ferrite_core::launch::Request::from_line(&line))
            .unwrap();
        app.settle();
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.explorer.current.dir.as_deref(), Some(tmp.path()));
        assert_eq!(
            app.explorer.current.selected_path(),
            Some(tmp.path().join("beta"))
        );
    }

    #[test]
    fn marks_remember_and_jump() {
        let tmp = tree();
        let mut app = app_at(tmp.path());
        app.explorer.perform(Action::Last);
        app.set_mark('a');
        assert_eq!(app.ui_state.marks["a"], tmp.path().join("readme.md"));
        assert!(app.ui_state_dirty);
        assert_eq!(
            app.marks_hint(),
            "Jump to mark:  a readme.md   ·   Esc cancels"
        );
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
    fn new_file_renames_in_place_menu_and_shortcut() {
        let (tmp, _trash, mut app) = app_with_trash();
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let frame = |app: &mut FerriteApp, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1240.0, 740.0))),
                events,
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| app.ui(ui));
        };
        let enter = egui::Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        frame(&mut app, vec![]);

        // Ctrl+Alt+N: an empty text file, already being renamed.
        app.dispatch(Action::NewFile);
        app.settle();
        frame(&mut app, vec![]);
        assert!(tmp.path().join("New Text Document.txt").is_file());
        let edit = app.inline_rename.as_ref().expect("renaming the new file");
        assert_eq!(edit.text, "New Text Document.txt");
        app.inline_rename = None;
        app.dispatch(Action::Undo);
        app.settle();
        assert!(!tmp.path().join("New Text Document.txt").exists());

        // New… lists Markdown; picking it creates the file.
        app.dispatch(Action::NewItem);
        frame(&mut app, vec![]);
        frame(&mut app, vec![egui::Event::Text("markdown".into())]);
        frame(&mut app, vec![enter]);
        assert!(app.new_menu.is_none());
        app.settle();
        assert!(
            tmp.path().join("New Markdown Document.md").is_file(),
            "{:?}",
            names(&app)
        );

        // A shortcut to the selected folder.
        app.inline_rename = None;
        app.explorer
            .navigate_to(tmp.path().to_path_buf(), Some("alpha".into()));
        app.settle();
        assert_eq!(selected(&app), "alpha");
        app.dispatch(Action::NewShortcut);
        app.settle();
        let link = tmp
            .path()
            .join(ferrite_core::ops::link_name(&tmp.path().join("alpha")));
        assert!(std::fs::symlink_metadata(&link).is_ok(), "{link:?}");
        assert_eq!(selected(&app), link.file_name().unwrap().to_string_lossy());
    }

    #[test]
    fn exports_the_folder_to_csv_and_undoes() {
        let (tmp, _trash, mut app) = app_with_trash();
        app.dispatch(Action::ExportCsv);
        assert!(app.prompt.is_some());
        let text = app.export_csv.take().expect("csv waiting for a name");
        app.prompt = None;
        app.write_csv("report.csv", text);
        app.settle();
        let saved = fs::read_to_string(tmp.path().join("report.csv")).unwrap();
        let rows = ferrite_core::csv::parse(&saved);
        assert_eq!(rows[0][..4], ["path", "name", "type", "size"]);
        let names: Vec<&str> = rows[1..].iter().map(|r| r[1].as_str()).collect();
        assert_eq!(names, ["alpha", "beta", "readme.md"]);
        let readme = &rows[3];
        assert_eq!(readme[0], tmp.path().join("readme.md").to_string_lossy());
        assert_eq!(readme[2], "file");
        assert_eq!(readme[5], "md");
        assert_eq!(rows[1][2], "folder");
        app.dispatch(Action::Undo);
        app.settle();
        assert!(!tmp.path().join("report.csv").exists());
    }

    #[test]
    fn windows_keys_type_ahead_to_names() {
        let tmp = tree();
        fs::write(tmp.path().join("bravo.txt"), "b").unwrap();
        let mut app = app_at(tmp.path());
        app.settle();
        app.choose_preset(Preset::Windows);
        assert!(app.keymap.type_ahead());
        assert!(app.config_texts["keys.toml"].contains("preset = \"windows\""));
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let mut time = 10.0;
        let mut frame = |app: &mut FerriteApp, events: Vec<egui::Event>, wait: f64| {
            time += wait;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1240.0, 740.0))),
                time: Some(time),
                events,
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| app.ui(ui));
        };
        let text = |t: &str| egui::Event::Text(t.into());
        frame(&mut app, vec![], 0.0);
        frame(&mut app, vec![text("r")], 0.1);
        assert_eq!(selected(&app), "readme.md");
        // "b" then "r" quickly: "br" matches bravo.txt, not beta.
        frame(&mut app, vec![text("b")], 2.0);
        assert_eq!(selected(&app), "beta");
        frame(&mut app, vec![text("r")], 0.2);
        assert_eq!(selected(&app), "bravo.txt");
        // The same letter again cycles through names starting with it.
        frame(&mut app, vec![text("a")], 2.0);
        assert_eq!(selected(&app), "alpha");
        frame(&mut app, vec![text("j")], 0.1);
        assert_eq!(selected(&app), "alpha", "j no longer moves down");

        app.choose_preset(Preset::Vim);
        assert!(!app.keymap.type_ahead());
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

    #[test]
    fn back_and_forward_return_to_folders_and_selections() {
        let tmp = tree();
        fs::write(tmp.path().join("alpha/inside.txt"), "x").unwrap();
        let mut app = app_at(tmp.path());
        app.dispatch(Action::MoveDown); // beta: the selection to come back to
        app.settle();
        app.explorer.navigate_to(tmp.path().join("alpha"), None);
        app.settle();
        app.explorer.navigate_to(tmp.path().join("beta"), None);
        app.settle();

        app.dispatch(Action::Back);
        app.settle();
        assert_eq!(app.explorer.current.dir, Some(tmp.path().join("alpha")));
        app.dispatch(Action::Back);
        app.settle();
        assert_eq!(app.explorer.current.dir.as_deref(), Some(tmp.path()));
        assert_eq!(selected(&app), "beta");
        app.dispatch(Action::Back); // nothing further back: stays
        app.settle();
        assert_eq!(app.explorer.current.dir.as_deref(), Some(tmp.path()));

        app.dispatch(Action::Forward);
        app.settle();
        app.dispatch(Action::Forward);
        app.settle();
        assert_eq!(app.explorer.current.dir, Some(tmp.path().join("beta")));
    }

    #[test]
    fn sorting_by_size_uses_folder_totals_and_reverses() {
        let tmp = tree();
        fs::write(tmp.path().join("big.bin"), vec![0u8; 1000]).unwrap();
        fs::write(tmp.path().join("small.txt"), "x").unwrap();
        let mut app = app_at(tmp.path());
        app.dispatch(Action::Last); // small.txt stays selected through sorts
        app.dispatch(Action::SortBySize);
        app.settle();
        assert_eq!(
            names(&app),
            ["alpha", "beta", "big.bin", "readme.md", "small.txt"]
        );
        assert_eq!(selected(&app), "small.txt");

        // Folder totals from the index put the bigger folder first.
        let sizes = ferrite_index::sizes::DirSizes {
            dir: tmp.path().to_path_buf(),
            children: [("beta".to_owned(), 5000), ("alpha".to_owned(), 10)].into(),
            ..Default::default()
        };
        app.explorer.set_sizes(Arc::new(sizes));
        assert_eq!(
            names(&app),
            ["beta", "alpha", "big.bin", "readme.md", "small.txt"]
        );
        assert_eq!(selected(&app), "small.txt");

        // The same key again reverses; name order is the way back.
        app.dispatch(Action::SortBySize);
        app.settle();
        assert_eq!(names(&app)[2..], ["small.txt", "readme.md", "big.bin"]);
        assert!(app.ui_state.sort.key == SortKey::Size && !app.ui_state.sort.descending);
        app.dispatch(Action::SortByName);
        app.settle();
        assert_eq!(
            names(&app),
            ["alpha", "beta", "big.bin", "readme.md", "small.txt"]
        );
        assert!(app.ui_state.sort.is_default());
    }

    #[test]
    fn files_open_in_other_apps_and_folder_shortcuts_open_here() {
        use ferrite_core::opener::Launch;
        let tmp = tree();
        fs::write(tmp.path().join("notes.txt"), "x").unwrap();
        fs::write(tmp.path().join("alpha.dir.lnk"), "").unwrap();
        let mut app = app_at(tmp.path());
        let log = app.launcher.log.clone();
        let taken = || std::mem::take(&mut *log.lock().unwrap());
        assert_eq!(
            names(&app),
            ["alpha", "beta", "alpha.dir.lnk", "notes.txt", "readme.md"]
        );

        // A folder opens inside Ferrite; nothing is launched.
        app.dispatch(Action::Open);
        app.settle();
        assert!(taken().is_empty());
        app.dispatch(Action::Parent);
        app.settle();

        // Enter on a file hands it to its app.
        app.dispatch(Action::Last);
        app.dispatch(Action::Open);
        app.settle();
        assert_eq!(taken(), [(Launch::Open, tmp.path().join("readme.md"))]);

        // A VISUAL range opens its files and skips its folders.
        app.dispatch(Action::ToggleVisual);
        for _ in 0..3 {
            app.dispatch(Action::MoveUp);
        }
        app.dispatch(Action::Open);
        app.settle();
        let opened: Vec<_> = taken().into_iter().map(|(_, p)| p).collect();
        let want = ["alpha.dir.lnk", "notes.txt", "readme.md"].map(|n| tmp.path().join(n));
        assert_eq!(opened, want);
        assert!(!app.explorer.is_visual());

        // Open with and Run as administrator need a file (Windows only).
        app.dispatch(Action::First);
        app.dispatch(Action::OpenWith);
        app.settle();
        assert!(taken().is_empty());
        if cfg!(windows) {
            assert_eq!(app.toasts.last(), Some("Select a file first"));
        }
        app.dispatch(Action::ShowInSystem);
        assert_eq!(taken(), [(Launch::Reveal, tmp.path().join("alpha"))]);

        // A shortcut to a folder goes there.
        app.dispatch(Action::MoveDown);
        app.dispatch(Action::MoveDown);
        app.dispatch(Action::Open);
        app.settle();
        assert_eq!(
            app.explorer.current.dir.as_deref(),
            Some(tmp.path().join("alpha").as_path())
        );
    }

    #[test]
    fn filtering_narrows_the_folder_and_follows_changes() {
        let tmp = tree();
        for name in ["Report-2026.pdf", "report-old.doc", "notes.txt"] {
            fs::write(tmp.path().join(name), "x").unwrap();
        }
        let mut app = app_at(tmp.path());
        app.dispatch(Action::Last);
        app.dispatch(Action::Filter);
        assert_eq!(app.filtering.as_deref(), Some(""));
        app.explorer.set_filter("rep");
        assert_eq!(names(&app), ["Report-2026.pdf", "report-old.doc"]);
        assert_eq!(selected(&app), "report-old.doc"); // still matches
        app.explorer.set_filter("2026");
        assert_eq!(selected(&app), "Report-2026.pdf"); // the first match
        assert_eq!(app.explorer.current.total(), 6);
        app.explorer.set_filter("rep 2026");
        assert_eq!(names(&app), ["Report-2026.pdf"]);
        app.explorer.set_filter("re");
        assert_eq!(
            names(&app),
            ["readme.md", "Report-2026.pdf", "report-old.doc"]
        );

        // Changes to the folder show up filtered.
        fs::write(tmp.path().join("prep.txt"), "x").unwrap();
        fs::write(tmp.path().join("zzz.txt"), "x").unwrap();
        app.explorer.refresh(None);
        app.settle();
        assert_eq!(
            names(&app),
            ["prep.txt", "readme.md", "Report-2026.pdf", "report-old.doc"]
        );
        assert_eq!(app.explorer.current.total(), 8);

        // Esc shows everything and keeps the selection.
        app.dispatch(Action::Last);
        app.filtering = None;
        app.dispatch(Action::Cancel);
        assert_eq!(names(&app).len(), 8);
        assert_eq!(selected(&app), "report-old.doc");

        // Leaving the folder drops its filter.
        app.explorer.set_filter("alp");
        app.dispatch(Action::Open);
        app.settle();
        app.dispatch(Action::Parent);
        app.settle();
        assert!(app.explorer.current.filter().is_none());
        assert_eq!(names(&app).len(), 8);
        assert_eq!(selected(&app), "alpha");
    }

    #[test]
    fn hidden_files_toggle_and_the_folder_we_are_in_stays_listed() {
        let tmp = tree();
        fs::write(tmp.path().join(".dotfile"), "").unwrap();
        fs::create_dir(tmp.path().join(".config")).unwrap();
        fs::write(tmp.path().join(".config").join("app.toml"), "").unwrap();
        let mut app = app_at(tmp.path());
        assert_eq!(names(&app), ["alpha", "beta", "readme.md"]);
        assert_eq!(app.explorer.current.hidden, 2);

        app.dispatch(Action::ToggleHidden);
        app.settle();
        assert_eq!(
            names(&app),
            [".config", "alpha", "beta", ".dotfile", "readme.md"]
        );
        assert_eq!(app.explorer.current.hidden, 0);
        assert!(app.ui_state.show_hidden && app.ui_state_dirty);

        // Inside a hidden folder with hidden files off, going up still
        // selects the folder we came from.
        app.dispatch(Action::First);
        app.dispatch(Action::Open);
        app.settle();
        app.dispatch(Action::ToggleHidden);
        app.settle();
        app.dispatch(Action::Parent);
        app.settle();
        assert_eq!(selected(&app), ".config");

        app.dispatch(Action::ToggleExtensions);
        assert!(app.explorer.hide_extensions);
    }

    #[test]
    fn column_widths_resize_save_and_carry_to_new_panes() {
        let tmp = tree();
        let mut app = app_at(tmp.path());
        let file = tmp.path().join("ui.toml");
        app.set_ui_state(UiState::default(), Some(file.clone()));
        app.dispatch(Action::WiderPreview);
        let narrower = app.explorer.widths;
        assert!(narrower.0[0] < theme::COLUMN_WIDTH);
        app.save_now();
        let saved = UiState::from_toml(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(saved.columns, narrower.0);
        app.dispatch(Action::SplitVertical);
        app.settle();
        assert_eq!(app.explorer.widths, narrower);
        app.dispatch(Action::ResetColumns);
        assert_eq!(app.explorer.widths, ColumnWidths::default());
    }

    #[test]
    fn listings_follow_changes_made_by_other_programs() {
        let tmp = tree();
        let mut app = app_at(tmp.path());
        app.explorer.perform(Action::Last);
        let selected = app.explorer.current.selected_entry().unwrap().name.clone();
        // Let the watcher pick up the folders on screen.
        pump_until(&mut app, |a| {
            a.dir_watch
                .as_ref()
                .is_some_and(|w| !w.watched().is_empty())
        });
        std::thread::sleep(std::time::Duration::from_millis(300));

        fs::write(tmp.path().join("aaa-from-elsewhere.txt"), "x").unwrap();
        pump_until(&mut app, |a| {
            a.explorer
                .current
                .entries
                .iter()
                .any(|e| e.name == "aaa-from-elsewhere.txt")
        });
        // The new file sorts first; the selection stays on the same file.
        let now = app.explorer.current.selected_entry().unwrap().name.clone();
        assert_eq!(now, selected);

        fs::remove_file(tmp.path().join("aaa-from-elsewhere.txt")).unwrap();
        pump_until(&mut app, |a| {
            !a.explorer
                .current
                .entries
                .iter()
                .any(|e| e.name == "aaa-from-elsewhere.txt")
        });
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
    fn content_search_finds_text_under_the_folder() {
        let (tmp, mut app) = indexed_app();
        fs::write(
            tmp.path().join("beta/notes.txt"),
            "eggs\nremember the Milk\n",
        )
        .unwrap();
        app.dispatch(Action::Search);
        let search = app.search.as_mut().unwrap();
        assert_eq!(search.root.as_deref(), Some(tmp.path()));
        search.query = "content:milk".into();
        search.refresh(app.index.as_mut().unwrap(), false);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let search = app.search.as_mut().unwrap();
            search.drain_content();
            if !search.content_running() {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "timed out");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let search = app.search.as_ref().unwrap();
        assert_eq!(search.total, 1);
        assert_eq!(
            search.results[0].path,
            tmp.path().join("beta").join("notes.txt")
        );
        assert_eq!(search.lines[0], (2, "remember the Milk".to_owned()));
        frames(&mut app, 1);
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
    fn duplicates_keep_one_copy_and_undo_brings_the_others_back() {
        let (tmp, _trash, mut app) = app_with_trash();
        for name in ["photo.jpg", "alpha/photo copy.jpg", "beta/photo.jpg"] {
            fs::write(tmp.path().join(name), [9u8; 5000]).unwrap();
        }
        app.dispatch(Action::FindDuplicates);
        assert!(app.timeline_active);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.timeline.as_mut().unwrap().pump_dupes() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        app.sync_shell();
        assert!(
            app.shell.status.starts_with("1 group · 9.8 KB wasted"),
            "{}",
            app.shell.status
        );
        app.dispatch(Action::KeepOldestCopies);
        app.settle();
        let left = ["photo.jpg", "alpha/photo copy.jpg", "beta/photo.jpg"]
            .iter()
            .filter(|n| tmp.path().join(n).exists())
            .count();
        assert_eq!(left, 1);
        assert!(app.toasts.last().unwrap().contains("2 duplicates"));
        app.dispatch(Action::Undo);
        app.settle();
        assert!(tmp.path().join("beta/photo.jpg").exists());
        assert!(tmp.path().join("alpha/photo copy.jpg").exists());
        app.dispatch(Action::FindDuplicates);
        assert!(!app.timeline_active, "the same key closes it");
    }

    #[test]
    fn scanning_a_drive_fills_the_disk_map() {
        let (_home, mut app) = indexed_app();
        let drive = tree();
        fs::create_dir_all(drive.path().join("target")).unwrap();
        fs::write(drive.path().join("target/disc.iso"), [0u8; 5000]).unwrap();
        app.dispatch(Action::AnalyzeDrive);
        assert!(app.drives.as_ref().unwrap().analyze);
        app.analyze_drive(drive.path().to_path_buf(), false);
        assert!(app.drives.is_none() && app.disk_map_active);
        pump_until(&mut app, |a| {
            a.disk_types.scan.as_ref().is_some_and(|s| s.done)
                && a.explorer.current_sizes().is_some_and(|s| s.complete)
        });
        let sizes = app.explorer.current_sizes().unwrap();
        assert_eq!(sizes.get("target"), Some(5000));
        frames(&mut app, 2);
        // A finished scan stays when the map is closed.
        app.dispatch(Action::Cancel);
        app.pump();
        assert!(app.disk_types.scan.is_some());
    }

    #[test]
    fn drives_popup_lists_drives_and_opens_one() {
        let tmp = tree();
        let mut app = app_at(tmp.path());
        app.dispatch(Action::Drives);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !app.drives.as_ref().unwrap().loaded {
            assert!(std::time::Instant::now() < deadline);
            frames(&mut app, 1);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let root = app
            .drives
            .as_ref()
            .unwrap()
            .selected()
            .unwrap()
            .root
            .clone();
        key_frame(&mut app, egui::Key::A);
        assert!(app.drives.is_none());
        assert!(app.disk_map_active);
        assert_eq!(app.explorer.current.dir.as_deref(), Some(root.as_path()));
    }

    #[test]
    fn recycle_bin_lists_items_and_asks_before_deleting_for_good() {
        use ferrite_core::bin::Item;
        let tmp = tree();
        let mut app = app_at(tmp.path());
        let mut view = TimelineView::recycle_bin();
        view.receive_bin(Ok(vec![
            Item::fake(&tmp.path().join("old.txt"), 100, Some(2048)),
            Item::fake(&tmp.path().join("photos"), 50, None),
        ]));
        app.timeline = Some(view);
        app.timeline_active = true;
        app.sync_shell();
        assert!(
            app.shell.status.starts_with("2 items · 2.0 KB"),
            "{}",
            app.shell.status
        );
        app.dispatch(Action::Trash);
        assert!(app.confirm.is_some(), "deleting for good asks first");
        key_frame(&mut app, egui::Key::N);
        assert!(app.confirm.is_none());
        assert_eq!(app.timeline.as_ref().unwrap().bin_items().len(), 2);
        app.dispatch(Action::EmptyRecycleBin);
        assert_eq!(app.confirm.as_ref().unwrap().1.len(), 2);
        key_frame(&mut app, egui::Key::Escape);
        assert!(app.confirm.is_none());
        app.dispatch(Action::RecycleBin);
        assert!(!app.timeline_active, "the same key closes it");
    }

    #[test]
    fn archives_browse_as_folders_extract_and_undo() {
        use std::io::Write;
        let (tmp, _trash, mut app) = app_with_trash();
        let z = tmp.path().join("pack.zip");
        let mut zip = zip::ZipWriter::new(fs::File::create(&z).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        for (name, text) in [("docs/a.md", "# A"), ("notes.txt", "hello")] {
            zip.start_file(name, opts).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        app.explorer.refresh(Some("pack.zip".to_owned()));
        app.settle();
        assert_eq!(selected(&app), "pack.zip");

        // Enter browses into it like a folder.
        app.dispatch(Action::Open);
        app.settle();
        assert_eq!(app.explorer.current.dir.as_deref(), Some(z.as_path()));
        assert_eq!(names(&app), ["docs", "notes.txt"]);

        // Extract here, inside an archive: copies out next to the archive.
        app.dispatch(Action::Last);
        app.dispatch(Action::ExtractHere);
        app.settle();
        assert_eq!(
            fs::read_to_string(tmp.path().join("notes.txt")).unwrap(),
            "hello"
        );

        // Back out and extract the whole archive into "pack".
        app.dispatch(Action::Parent);
        app.settle();
        assert_eq!(selected(&app), "pack.zip");
        app.dispatch(Action::ExtractHere);
        app.settle();
        assert_eq!(
            fs::read_to_string(tmp.path().join("pack/docs/a.md")).unwrap(),
            "# A"
        );
        app.dispatch(Action::Undo);
        app.settle();
        assert!(!tmp.path().join("pack").exists());
        assert!(z.exists());
    }

    #[test]
    fn cleanup_suggests_build_output_and_trashes_a_group_with_undo() {
        let (tmp, _trash, mut app) = app_with_trash();
        let proj = tmp.path().join("proj");
        fs::create_dir_all(proj.join("target/debug")).unwrap();
        fs::write(proj.join("Cargo.toml"), "[package]").unwrap();
        fs::write(proj.join("target/debug/app.exe"), [0u8; 4096]).unwrap();
        fs::create_dir_all(tmp.path().join("web/node_modules/x")).unwrap();
        fs::write(tmp.path().join("web/node_modules/x/i.js"), "x").unwrap();
        app.dispatch(Action::CleanUp);
        assert!(app.timeline_active);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.timeline.as_mut().unwrap().pump_dupes() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        app.sync_shell();
        assert!(
            app.shell.status.starts_with("1 group · 4.0 KB can go"),
            "{}",
            app.shell.status
        );
        app.dispatch(Action::TrashGroup);
        app.settle();
        assert!(!proj.join("target").exists() && !tmp.path().join("web/node_modules").exists());
        assert!(proj.join("Cargo.toml").exists());
        assert!(app.toasts.last().unwrap().contains("2 items"));
        app.dispatch(Action::Undo);
        app.settle();
        assert!(proj.join("target/debug/app.exe").exists());
        app.dispatch(Action::CleanUp);
        assert!(!app.timeline_active, "the same key closes it");
    }

    #[test]
    fn largest_files_list_filters_and_reveals() {
        let (tmp, mut app) = indexed_app();
        fs::write(tmp.path().join("beta/movie.mp4"), [0u8; 5000]).unwrap();
        app.dispatch(Action::LargestFiles);
        assert!(app.timeline_active);
        // The watcher adds the new file; the list asks again on its own.
        pump_until(&mut app, |a| {
            a.timeline
                .as_ref()
                .is_some_and(|t| t.files.first().is_some_and(|f| f.name == "movie.mp4"))
        });
        app.sync_shell();
        assert_eq!(
            app.shell.tabs.last().map(String::as_str),
            Some("Largest files")
        );
        let names = |app: &FerriteApp| -> Vec<String> {
            let t = app.timeline.as_ref().unwrap();
            t.files.iter().map(|f| f.name.clone()).collect()
        };
        assert_eq!(names(&app)[0], "movie.mp4", "{:?}", names(&app));
        assert!(names(&app).contains(&"annual-report.pdf".to_owned()));

        app.dispatch(Action::Filter);
        assert!(app.filtering_largest && app.prompt.is_some());
        app.prompt = None;
        app.filtering_largest = false;
        app.filter_largest("ext:pdf");
        pump_until(&mut app, |a| {
            a.timeline
                .as_ref()
                .is_some_and(|t| t.loaded && t.files.len() == 1)
        });
        assert_eq!(names(&app), ["annual-report.pdf"]);

        app.dispatch(Action::Open);
        app.settle();
        assert!(!app.timeline_active);
        assert_eq!(selected(&app), "annual-report.pdf");

        // Shift+T switches the tab to the timeline; Shift+T again closes it.
        app.timeline_active = true;
        app.dispatch(Action::Timeline);
        assert_eq!(app.timeline.as_ref().unwrap().title(), "Timeline");
        app.dispatch(Action::Timeline);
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

    fn dir_of(app: &FerriteApp) -> PathBuf {
        app.explorer.current.dir.clone().unwrap()
    }

    #[test]
    fn panes_split_focus_and_close() {
        let tmp = tree();
        let mut app = app_at(tmp.path());
        app.dispatch(Action::SplitVertical);
        app.settle();
        assert_eq!(app.tabs[0].root.leaves().len(), 2);
        assert_eq!(app.panes.len(), 1, "the other pane is stashed");
        app.explorer.navigate_to(tmp.path().join("alpha"), None);
        app.settle();
        app.dispatch(Action::NextPane);
        assert_eq!(dir_of(&app), tmp.path());
        app.dispatch(Action::PrevPane);
        assert_eq!(dir_of(&app), tmp.path().join("alpha"));

        app.dispatch(Action::SplitHorizontal);
        app.settle();
        assert_eq!(app.tabs[0].root.leaves().len(), 3);
        app.dispatch(Action::ClosePane);
        app.dispatch(Action::ClosePane);
        assert_eq!(app.tabs[0].root.leaves().len(), 1);
        assert!(app.panes.is_empty());
        app.dispatch(Action::ClosePane);
        assert_eq!(app.tabs[0].root.leaves().len(), 1, "last pane stays");
    }

    #[test]
    fn settings_edit_the_toml_files_and_apply_at_once() {
        use crate::settings_view::{Change, Control, Section};
        let tmp = tree();
        let mut app = app_at(tmp.path());
        let config = format!("# mine\n{}", Settings::default_toml());
        app.apply_config("config.toml", &config);
        app.apply_config("keys.toml", &Keymap::default_toml());
        app.dispatch(Action::Settings);
        assert!(app.settings_view.is_some());

        app.apply_setting(Change::Toggle("verify_copies", true));
        app.apply_setting(Change::Text("roots", "D:/a; E:/b".into()));
        let text = app.config_texts["config.toml"].clone();
        assert!(text.starts_with("# mine\n"), "comments stay: {text}");
        let parsed = Settings::from_toml(&text).unwrap();
        assert!(parsed.copy.verify);
        assert_eq!(
            parsed.index.roots,
            [PathBuf::from("D:/a"), PathBuf::from("E:/b")]
        );

        let chord = crate::keymap::Chord::parse("ctrl+alt+j").unwrap();
        app.apply_setting(Change::Bind(Action::Copy, chord));
        assert_eq!(app.keymap.shortcut(Action::Copy), Some(chord));
        app.apply_setting(Change::Bind(Action::Paste, chord));
        let items = app.settings_items();
        let copy = items.iter().find(|i| i.id == "copy").unwrap();
        assert_eq!(copy.section, Section::Keys);
        let Control::Keys { conflicts, .. } = &copy.control else {
            panic!("not a key row");
        };
        assert_eq!(conflicts, &[Action::Paste.title().to_owned()]);
        app.apply_setting(Change::ResetKey(Action::Copy));
        assert_ne!(app.keymap.shortcut(Action::Copy), Some(chord));

        app.apply_setting(Change::Text("text_kb", "64".into()));
        app.apply_setting(Change::Text("image_megapixels", "lots".into()));
        app.apply_setting(Change::Text("skip", "out; tmp".into()));
        app.apply_setting(Change::Text("start_folder", "D:/work".into()));
        app.apply_setting(Change::Toggle("single_instance", false));
        app.apply_setting(Change::Plugin("tidy.lua".into(), false));
        let text = app.config_texts["config.toml"].clone();
        let parsed = Settings::from_toml(&text).unwrap();
        assert_eq!(parsed.preview.text_kb, 64);
        assert_eq!(
            parsed.preview.image_megapixels, 120,
            "not a number: unchanged"
        );
        assert_eq!(app.index_skip, ["out", "tmp"]);
        assert_eq!(parsed.general.start_folder, PathBuf::from("D:/work"));
        assert!(!parsed.general.single_instance);
        assert!(ferrite_plugins::is_off(app.plugin_settings(), "tidy"));
        app.apply_setting(Change::Text("skip", " ".into()));
        let parsed = Settings::from_toml(&app.config_texts["config.toml"]).unwrap();
        assert_eq!(
            parsed.index.skip, None,
            "empty goes back to the built-in list"
        );

        let theme =
            theme::Palette::default_toml().replace("ember = \"#E8743B\"", "ember = \"#123456\"");
        let light = settings_glue::set_theme_preset(&theme, "light").unwrap();
        assert!(light.contains("preset = \"light\""));
        assert!(light.contains("ember = \"#123456\""), "own colors stay");
        assert!(!light.contains("panel = "), "default colors go");
    }

    #[test]
    fn listing_the_settings_rows_is_cheap() {
        let tmp = tree();
        let mut app = app_at(tmp.path());
        app.apply_config("config.toml", Settings::default_toml());
        let mut times: Vec<_> = (0..50)
            .map(|_| {
                let start = std::time::Instant::now();
                assert!(app.settings_items().len() > 50);
                start.elapsed()
            })
            .collect();
        times.sort();
        println!("settings rows: {:?} median", times[25]);
        assert!(times[25] < std::time::Duration::from_millis(8), "{times:?}");
    }

    #[test]
    fn new_window_and_detaching_a_tab_open_its_folder_elsewhere() {
        let tmp = tree();
        let mut app = app_at(tmp.path());
        crate::new_window::take_opened();
        app.dispatch(Action::NewWindow);
        assert_eq!(crate::new_window::take_opened(), [tmp.path().to_path_buf()]);

        // The only tab stays put.
        app.detach_tab(0);
        assert!(crate::new_window::take_opened().is_empty());
        assert_eq!(app.tabs.len(), 1);

        app.dispatch(Action::NewTab);
        app.settle();
        app.explorer.navigate_to(tmp.path().join("beta"), None);
        app.settle();
        app.dispatch(Action::NextTab);
        app.detach_tab(1);
        assert_eq!(crate::new_window::take_opened(), [tmp.path().join("beta")]);
        assert_eq!(
            (app.tabs.len(), dir_of(&app)),
            (1, tmp.path().to_path_buf())
        );
    }

    #[test]
    fn tabs_open_cycle_and_close() {
        let tmp = tree();
        let mut app = app_at(tmp.path());
        app.dispatch(Action::NewTab);
        app.settle();
        app.explorer.navigate_to(tmp.path().join("beta"), None);
        app.settle();
        app.sync_shell();
        assert_eq!(app.shell.tabs.len(), 2);
        assert_eq!(app.shell.active_tab, 1);
        assert_eq!(app.shell.tabs[1], "beta");
        app.dispatch(Action::NextTab);
        assert_eq!(dir_of(&app), tmp.path());
        app.dispatch(Action::PrevTab);
        assert_eq!(dir_of(&app), tmp.path().join("beta"));
        app.dispatch(Action::CloseTab);
        assert_eq!(
            (app.tabs.len(), dir_of(&app)),
            (1, tmp.path().to_path_buf())
        );
        app.dispatch(Action::CloseTab);
        assert_eq!(app.tabs.len(), 1, "last tab stays");
    }

    #[test]
    fn an_unfinished_copy_is_offered_at_the_next_start() {
        use ferrite_core::journal::Journal;
        for (key, finished) in [(egui::Key::R, true), (egui::Key::U, false)] {
            let (tmp, _trash, mut app) = app_with_trash();
            let journals = tmp.path().join("journals");
            let copy = Op::Copy {
                from: tmp.path().join("readme.md"),
                to: tmp.path().join("beta").join("readme.md"),
            };
            drop(Journal::create(&journals, &[copy]).unwrap());
            app.set_journal_dir(journals.clone());
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while app.file_ops.interrupted().is_none() {
                assert!(std::time::Instant::now() < deadline);
                app.pump();
            }
            frames(&mut app, 2);
            key_frame(&mut app, key);
            assert!(app.file_ops.interrupted().is_none());
            app.settle();
            let copied = tmp.path().join("beta").join("readme.md").exists();
            assert_eq!(copied, finished);
            assert_eq!(fs::read_dir(&journals).unwrap().count(), 0);
        }
    }

    #[test]
    fn compare_panes_marks_differences_and_copies_them_across() {
        use ferrite_core::compare::Diff;
        let (tmp, _trash, mut app) = app_with_trash();
        let mirror = tmp.path().join("mirror");
        fs::create_dir(&mirror).unwrap();
        fs::write(mirror.join("readme.md"), "old").unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        fs::File::options()
            .write(true)
            .open(mirror.join("readme.md"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        fs::write(mirror.join("extra.txt"), "x").unwrap();
        app.explorer.refresh(None);
        app.settle();

        app.dispatch(Action::ComparePanes);
        assert!(!app.compare_panes, "needs two panes");
        app.dispatch(Action::SplitVertical);
        app.settle();
        app.explorer.navigate_to(mirror.clone(), None);
        app.settle();
        app.dispatch(Action::PrevPane);
        app.settle();
        app.dispatch(Action::ComparePanes);
        assert!(app.compare_panes);
        let (_, here) = app.explorer.diffs.clone().unwrap();
        assert_eq!(here.get("alpha"), Some(&Diff::OnlyHere));
        assert_eq!(here.get("mirror"), Some(&Diff::OnlyHere));
        assert_eq!(here.get("readme.md"), Some(&Diff::Newer));
        let there = app.panes.values().find_map(|p| p.diffs.clone()).unwrap().1;
        assert_eq!(there.get("extra.txt"), Some(&Diff::OnlyHere));
        assert_eq!(there.get("readme.md"), Some(&Diff::Older));
        app.sync_shell();
        assert!(
            app.shell.status.contains("Compare: 3 only here · 1 newer"),
            "{}",
            app.shell.status
        );
        frames(&mut app, 1);

        // Copying sends what is missing or newer (not the mirror folder
        // itself, which the other pane shows).
        app.dispatch(Action::CopyDifferences);
        app.settle();
        // The newer readme.md clashes with the older one: replace it.
        assert_eq!(
            app.file_ops.conflict().and_then(|c| c.current()),
            Some("readme.md")
        );
        key_frame(&mut app, egui::Key::O);
        assert!(app.file_ops.conflict().is_none());
        app.settle();
        assert!(mirror.join("alpha").is_dir());
        assert!(mirror.join("beta").is_dir());
        assert_ne!(fs::read_to_string(mirror.join("readme.md")).unwrap(), "old");
        assert!(!mirror.join("readme (copy).md").exists());
        app.dispatch(Action::Undo);
        app.settle();
        assert_eq!(fs::read_to_string(mirror.join("readme.md")).unwrap(), "old");
        assert!(!mirror.join("alpha").exists());
        app.dispatch(Action::ComparePanes);
        assert!(app.explorer.diffs.is_none());
    }

    #[test]
    fn copy_and_move_to_the_other_pane() {
        let (tmp, _trash, mut app) = app_with_trash();
        app.dispatch(Action::SplitVertical);
        app.settle();
        app.explorer.navigate_to(tmp.path().join("alpha"), None);
        app.settle();
        app.dispatch(Action::PrevPane);
        app.explorer.perform(Action::Last); // readme.md
        app.dispatch(Action::CopyToPane);
        app.settle();
        assert!(tmp.path().join("alpha/readme.md").exists());
        assert!(tmp.path().join("readme.md").exists());
        assert!(
            app.panes
                .values()
                .any(|p| p.current.entries.iter().any(|e| e.name == "readme.md")),
            "the other pane refreshed"
        );
        app.explorer.perform(Action::First); // alpha... pick beta
        app.explorer.perform(Action::MoveDown);
        app.dispatch(Action::MoveToPane);
        app.settle();
        assert!(tmp.path().join("alpha/beta").is_dir());
        assert!(!tmp.path().join("beta").exists());
        app.dispatch(Action::Undo);
        app.settle();
        assert!(tmp.path().join("beta").is_dir());
    }

    #[test]
    fn workspaces_save_and_restore_layouts() {
        let tmp = tree();
        let cfg = tempfile::tempdir().unwrap();
        let mut app = app_at(tmp.path());
        let file = cfg.path().join("workspaces.toml");
        app.set_workspaces(Workspaces::default(), Some(file.clone()));
        app.dispatch(Action::SplitVertical);
        app.settle();
        app.explorer.navigate_to(tmp.path().join("alpha"), None);
        app.settle();
        app.dispatch(Action::NewTab);
        app.settle();
        app.save_workspace("Work");
        pump_until(&mut app, |_| file.exists());
        let saved = Workspaces::from_toml(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(saved.list[0].tabs.len(), 2);

        app.dispatch(Action::CloseTab);
        app.dispatch(Action::ClosePane);
        assert_eq!((app.tabs.len(), app.panes.len()), (1, 0));
        app.dispatch(Action::Workspace(1));
        app.settle();
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.active_tab, 1);
        assert_eq!(app.tabs[0].root.leaves().len(), 2);
        app.dispatch(Action::PrevTab);
        assert_eq!(dir_of(&app), tmp.path().join("alpha"));
        app.dispatch(Action::Workspace(5));
        assert_eq!(app.tabs.len(), 2, "an empty slot changes nothing");
    }

    #[test]
    fn workspace_picker_renames_deletes_and_moves() {
        let tmp = tree();
        let cfg = tempfile::tempdir().unwrap();
        let mut app = app_at(tmp.path());
        let file = cfg.path().join("workspaces.toml");
        app.set_workspaces(Workspaces::default(), Some(file.clone()));
        for name in ["Work", "Home", "Play"] {
            app.save_workspace(name);
        }
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let frame = |app: &mut FerriteApp, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1240.0, 740.0))),
                events,
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| app.ui(ui));
        };
        let key = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        let names = |app: &FerriteApp| {
            app.workspaces
                .list
                .iter()
                .map(|w| w.name.clone())
                .collect::<Vec<_>>()
        };
        app.dispatch(Action::OpenWorkspace);
        frame(&mut app, vec![]);
        frame(&mut app, vec![key(Key::ArrowDown, Modifiers::ALT)]);
        assert_eq!(names(&app), ["Home", "Work", "Play"]);
        frame(&mut app, vec![key(Key::ArrowDown, Modifiers::ALT)]);
        assert_eq!(
            names(&app),
            ["Home", "Play", "Work"],
            "the moved row stays highlighted"
        );
        frame(&mut app, vec![key(Key::Delete, Modifiers::NONE)]);
        assert_eq!(names(&app), ["Home", "Play"]);
        frame(&mut app, vec![key(Key::Z, Modifiers::COMMAND)]);
        assert_eq!(names(&app), ["Home", "Play", "Work"]);

        frame(&mut app, vec![key(Key::F2, Modifiers::NONE)]);
        assert!(app.prompt.is_some());
        app.prompt.as_mut().unwrap().text = "Office".to_owned();
        frame(&mut app, vec![key(Key::Enter, Modifiers::NONE)]);
        frame(&mut app, vec![]);
        assert_eq!(names(&app), ["Home", "Play", "Office"]);
        assert!(app.workspace_picker.is_some(), "the picker stays open");
        app.dispatch(Action::Workspace(3));
        pump_until(&mut app, |app| {
            fs::read_to_string(&file)
                .ok()
                .and_then(|t| Workspaces::from_toml(&t).ok())
                .is_some_and(|w| w.list.len() == 3 && w.list[2].name == "Office")
                && app.workspaces.list.len() == 3
        });
    }

    #[test]
    fn typing_filters_and_keys_finish_it() {
        let tmp = tree();
        let mut app = app_at(tmp.path());
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let frame = |app: &mut FerriteApp, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1240.0, 740.0))),
                events,
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| app.ui(ui));
        };
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        frame(&mut app, vec![]);
        app.dispatch(Action::Filter);
        frame(&mut app, vec![egui::Event::Text("et".into())]);
        assert_eq!(names(&app), ["beta"]);
        assert!(app.shell.status.starts_with("Filter: et"));
        assert!(
            app.shell.status.contains("1 match of 3 items"),
            "{}",
            app.shell.status
        );
        frame(&mut app, vec![key(Key::Backspace)]);
        assert_eq!(names(&app), ["beta", "readme.md"]);

        // Enter keeps the filter and gives the keys back; Esc then clears it.
        frame(&mut app, vec![key(Key::Enter)]);
        assert!(app.filtering.is_none());
        assert_eq!(names(&app), ["beta", "readme.md"]);
        frame(&mut app, vec![key(Key::Escape)]);
        assert_eq!(names(&app).len(), 3);
    }

    #[test]
    fn f2_renames_in_the_row_and_tab_moves_on() {
        let tmp = tree();
        for name in ["notes.txt", "todo.txt"] {
            fs::write(tmp.path().join(name), "x").unwrap();
        }
        let mut app = app_at(tmp.path());
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let frame = |app: &mut FerriteApp, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1240.0, 740.0))),
                events,
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| app.ui(ui));
        };
        let key = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        frame(&mut app, vec![]);
        app.dispatch(Action::First);
        app.dispatch(Action::MoveDown);
        app.dispatch(Action::MoveDown);
        assert_eq!(selected(&app), "notes.txt");
        app.dispatch(Action::Rename);
        frame(&mut app, vec![]); // draws the box, selects "notes"
        frame(&mut app, vec![egui::Event::Text("ideas".into())]);
        assert_eq!(app.inline_rename.as_ref().unwrap().text, "ideas.txt");

        // Tab applies and moves on to the next row.
        frame(&mut app, vec![key(Key::Tab, Modifiers::NONE)]);
        app.settle();
        assert!(tmp.path().join("ideas.txt").exists());
        assert!(!tmp.path().join("notes.txt").exists());
        assert_eq!(selected(&app), "readme.md");
        assert_eq!(app.inline_rename.as_ref().unwrap().old, "readme.md");

        // A taken name keeps the box open.
        app.inline_rename.as_mut().unwrap().text = "todo.txt".into();
        frame(&mut app, vec![key(Key::Enter, Modifiers::NONE)]);
        assert!(app.inline_rename.is_some());
        assert_eq!(
            app.toasts.last(),
            Some("\"todo.txt\" already exists in this folder")
        );
        frame(&mut app, vec![key(Key::Escape, Modifiers::NONE)]);
        assert!(app.inline_rename.is_none());
        assert!(tmp.path().join("readme.md").exists());

        // It is an ordinary operation: undo brings the old name back.
        app.dispatch(Action::Undo);
        app.settle();
        assert!(tmp.path().join("notes.txt").exists());

        // F2 on a VISUAL range of several items opens bulk rename.
        app.dispatch(Action::ToggleVisual);
        app.dispatch(Action::MoveDown);
        app.dispatch(Action::Rename);
        assert!(app.rename.is_some() && app.inline_rename.is_none());
    }

    #[test]
    fn mouse_picks_box_select_and_actions_use_them() {
        use crate::explorer::ColumnRole::Current;
        let (tmp, _trash, mut app) = app_with_trash();
        fs::write(tmp.path().join("c.txt"), [0u8; 10]).unwrap();
        fs::write(tmp.path().join("d.txt"), [0u8; 20]).unwrap();
        app.explorer.refresh(None);
        app.settle();
        assert_eq!(
            names(&app),
            ["alpha", "beta", "c.txt", "d.txt", "readme.md"]
        );
        let ctrl = Modifiers::COMMAND;
        let file_names = |app: &FerriteApp| -> Vec<String> {
            let targets = app.explorer.targets().into_iter();
            targets
                .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
                .collect()
        };

        // Ctrl+click adds the clicked row to the selected one, and toggles.
        app.explorer.click_with(Current, 2, Modifiers::NONE);
        app.explorer.click_with(Current, 4, ctrl);
        assert_eq!(file_names(&app), ["c.txt", "readme.md"]);
        assert_eq!(selected(&app), "readme.md");
        app.explorer.click_with(Current, 3, ctrl);
        app.explorer.click_with(Current, 4, ctrl);
        assert_eq!(file_names(&app), ["c.txt", "d.txt"]);
        assert_eq!(app.explorer.chosen_summary(), (2, 30));
        app.sync_shell();
        assert!(
            app.shell.status.starts_with("2 of 5 items selected · 30 B"),
            "{}",
            app.shell.status
        );

        // Shift+click selects a range; a plain click selects one row.
        app.explorer.click_with(Current, 1, Modifiers::NONE);
        app.explorer.click_with(Current, 3, Modifiers::SHIFT);
        assert_eq!(file_names(&app), ["beta", "c.txt", "d.txt"]);
        app.explorer.click_with(Current, 0, Modifiers::NONE);
        assert_eq!(file_names(&app), ["alpha"]);

        // Select all, invert, none.
        app.dispatch(Action::SelectAll);
        assert_eq!(app.explorer.targets().len(), 5);
        app.dispatch(Action::ToggleVisual); // a range from the cursor...
        app.dispatch(Action::MoveDown);
        app.dispatch(Action::InvertSelection); // ...inverted into picks
        assert_eq!(file_names(&app), ["c.txt", "d.txt", "readme.md"]);
        app.dispatch(Action::Cancel);
        assert_eq!(file_names(&app), ["beta"]);

        // A box over the drawn rows picks them.
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1240.0, 900.0))),
            ..Default::default()
        };
        let _ = ctx.run_ui(input, |ui| app.ui(ui));
        let row = |i: usize| {
            let mut rows = app.explorer.visible.iter();
            rows.find(|r| r.role == Current && r.index == i)
                .unwrap()
                .rect
        };
        let area = Rect::from_two_pos(row(2).center(), row(3).center());
        app.explorer.pick_in_box(area, false);
        assert_eq!(file_names(&app), ["c.txt", "d.txt"]);

        // Every action uses the picks.
        app.dispatch(Action::Trash);
        app.settle();
        assert_eq!(names(&app), ["alpha", "beta", "readme.md"]);
    }

    #[test]
    fn copy_as_path_and_name() {
        let tmp = tree();
        let mut app = app_at(tmp.path());
        app.dispatch(Action::Last);
        app.dispatch(Action::CopyPath);
        let path = tmp.path().join("readme.md");
        assert_eq!(
            app.copy_text.take(),
            Some(format!("\"{}\"", path.display()))
        );
        app.dispatch(Action::SelectAll);
        app.dispatch(Action::CopyName);
        assert_eq!(
            app.copy_text.take().as_deref(),
            Some("alpha\r\nbeta\r\nreadme.md")
        );
        assert_eq!(app.toasts.last(), Some("Copied 3 names"));
    }

    #[test]
    fn renders_split_panes() {
        let tmp = tree();
        let mut app = app_at(tmp.path());
        app.dispatch(Action::SplitVertical);
        app.dispatch(Action::SplitHorizontal);
        app.settle();
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1240.0, 740.0))),
            ..Default::default()
        };
        for _ in 0..3 {
            let _ = ctx.run_ui(input.clone(), |ui| app.ui(ui));
        }
        assert_eq!(app.zones.len(), 3);
        assert!(app.zones.iter().all(|(_, z)| !z.is_empty()));
        app.dispatch(Action::SaveWorkspace);
        let _ = ctx.run_ui(input.clone(), |ui| app.ui(ui));
        assert!(app.prompt.is_some());
    }

    #[test]
    fn terminal_and_explorer_follow_each_other() {
        let tmp = tree();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let root = PathBuf::from(
            root.to_string_lossy()
                .trim_start_matches(r"\\?\")
                .to_owned(),
        );
        let mut app = app_at(&root);
        app.dispatch(Action::ToggleTerminal);
        assert!(app.terminal_open && app.terminal.is_some());
        // A shell still starting up can drop a `cd` typed too early, so
        // both directions are retried until the shell answers.
        let retry = |app: &mut FerriteApp,
                     mut send: Box<dyn FnMut(&mut FerriteApp)>,
                     done: &dyn Fn(&FerriteApp) -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(40);
            let mut next = std::time::Instant::now();
            while !done(app) {
                let now = std::time::Instant::now();
                assert!(now < deadline, "timed out");
                if now >= next {
                    send(app);
                    next = now + std::time::Duration::from_secs(4);
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
                app.pump();
            }
        };
        let alpha = root.join("alpha");
        app.explorer.navigate_to(alpha.clone(), None);
        retry(
            &mut app,
            Box::new(|a| a.terminal.as_mut().unwrap().synced = None),
            &|a| a.terminal.as_ref().unwrap().cwd.as_deref() == Some(&alpha),
        );
        let beta = root.join("beta");
        let cd = terminal::cd_command(&beta);
        retry(
            &mut app,
            Box::new(move |a| a.terminal.as_ref().unwrap().send(cd.clone())),
            &|a| a.explorer.current.dir.as_deref() == Some(&beta),
        );
        app.dispatch(Action::ToggleTerminal);
        assert!(!app.terminal_open, "focused terminal closes on Ctrl+T");
    }

    fn frames(app: &mut FerriteApp, n: usize) {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1240.0, 740.0))),
            ..Default::default()
        };
        for _ in 0..n {
            let _ = ctx.run_ui(input.clone(), |ui| app.ui(ui));
        }
    }

    /// One frame (after an empty one, so popups are open) pressing `key`.
    fn key_frame(app: &mut FerriteApp, key: egui::Key) {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let screen = Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1240.0, 740.0)));
        let empty = egui::RawInput {
            screen_rect: screen,
            ..Default::default()
        };
        let _ = ctx.run_ui(empty, |ui| app.ui(ui));
        let press = egui::RawInput {
            screen_rect: screen,
            time: Some(1.0),
            events: vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let _ = ctx.run_ui(press, |ui| app.ui(ui));
    }

    #[test]
    fn the_context_menu_runs_actions_and_folder_properties() {
        let tmp = tree();
        let mut app = app_at(tmp.path());
        app.settle();
        app.dispatch(Action::ContextMenu);
        let menu = app.context_menu.as_ref().expect("menu");
        assert!(menu.on_items || app.explorer.visible.is_empty());
        // The folder menu's Properties shows the folder itself.
        app.context_menu = Some(ContextMenu::new(egui::Pos2::ZERO, false, false));
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 800.0),
            )),
            ..Default::default()
        };
        let _ = ctx.run_ui(input.clone(), |ui| app.ui(ui));
        let mut keys = input;
        for key in [egui::Key::ArrowUp, egui::Key::Enter] {
            keys.events.push(egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            });
        }
        let _ = ctx.run_ui(keys, |ui| app.ui(ui));
        assert!(app.context_menu.is_none());
        if ferrite_core::shell_menu::SUPPORTED {
            // Up from the top wraps to "Show more options": the shell menu.
            assert!(app.shell_menu.is_some());
        } else {
            assert!(app.properties.is_some(), "Folder properties");
        }
    }

    #[test]
    fn disk_images_mount_and_new_drives_offer_a_link() {
        let tmp = tree();
        let image = tmp.path().join("disk.iso");
        std::fs::write(&image, b"").unwrap();
        let mut app = app_at(tmp.path());
        app.explorer.reveal(&image);
        app.settle();
        app.dispatch(Action::MountImage);
        let log = app.launcher.log.lock().unwrap().clone();
        if Action::MountImage.available() {
            assert_eq!(log, [(Launch::Mount, image)]);
        } else {
            assert!(log.is_empty(), "Windows only");
        }
        app.toasts
            .link("Drive E: connected", tmp.path().to_path_buf());
        assert_eq!(app.toasts.last(), Some("Drive E: connected"));
    }

    #[test]
    fn a_drive_being_removed_is_let_go() {
        let drive = tree();
        let home = tempfile::tempdir().unwrap();
        let mut app = FerriteApp::new(
            || {},
            drive.path().join("src"),
            Some(home.path().to_path_buf()),
        );
        app.settle();
        app.release_drive(drive.path());
        assert_eq!(app.explorer.current.dir.as_deref(), Some(home.path()));
        app.settle();
        let watched = app.dir_watch.as_ref().map(|w| w.watched().clone());
        assert!(
            watched
                .unwrap_or_default()
                .iter()
                .all(|d| !d.starts_with(drive.path()))
        );
        // Ejecting reports back (tests never eject a real drive).
        app.eject(drive.path().to_path_buf());
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        while app.ejects.is_some() && Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
            app.pump_drives();
        }
        assert!(app.ejects.is_none());
    }

    #[test]
    fn the_toolbar_runs_actions_from_clicks() {
        let tmp = tree();
        let mut app = app_at(tmp.path());
        app.dispatch(Action::ToggleToolbar);
        assert!(app.ui_state.toolbar);
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 800.0));
        let frame = |events: Vec<egui::Event>| egui::RawInput {
            screen_rect: Some(screen),
            events,
            ..Default::default()
        };
        let _ = ctx.run_ui(frame(Vec::new()), |ui| app.ui(ui));
        // Click the first toolbar button ("New"), which opens the New menu.
        let at = egui::pos2(
            theme::BAR_PADDING_X + 10.0,
            theme::TITLE_BAR_HEIGHT + theme::PATH_BAR_HEIGHT + theme::TOOLBAR_HEIGHT / 2.0,
        );
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let _ = ctx.run_ui(
            frame(vec![egui::Event::PointerMoved(at), button(true)]),
            |ui| app.ui(ui),
        );
        let _ = ctx.run_ui(frame(vec![button(false)]), |ui| app.ui(ui));
        let _ = ctx.run_ui(frame(Vec::new()), |ui| app.ui(ui));
        assert!(app.new_menu.is_some(), "New opened its menu");
    }

    #[test]
    fn the_sidebar_pins_folders_and_takes_drops() {
        let tmp = tree();
        let mut app = app_at(tmp.path());
        app.settle();
        let target = app.pin_target().expect("a folder to pin");
        app.dispatch(Action::PinFolder);
        assert_eq!(app.ui_state.pinned, std::slice::from_ref(&target));
        app.dispatch(Action::ToggleSidebar);
        assert!(app.ui_state.sidebar);
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1400.0, 800.0),
            )),
            ..Default::default()
        };
        let _ = ctx.run_ui(input, |ui| app.ui(ui));
        assert!(app.sidebar_zones.iter().any(|z| z.dir == target && z.row));
        app.dispatch(Action::PinFolder);
        assert!(app.ui_state.pinned.is_empty());
        app.dispatch(Action::ToggleSidebar);
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| app.ui(ui));
        assert!(app.sidebar_zones.is_empty());
    }

    #[test]
    fn ctrl_d_toggles_detail_columns_and_remembers_them() {
        let tmp = tree();
        let mut app = app_at(tmp.path());
        app.settle();
        assert!(!app.explorer.details);
        app.dispatch(Action::ToggleDetails);
        assert!(app.explorer.details && app.ui_state.details && app.ui_state_dirty);
        // New panes start with the details on too.
        let ex = app.new_explorer(tmp.path().to_path_buf());
        assert!(ex.details);
        app.dispatch(Action::ToggleDetails);
        assert!(!app.explorer.details);
        assert_eq!(
            Keymap::default().shortcut(Action::ToggleDetails),
            crate::keymap::Chord::parse("ctrl+d").ok()
        );
    }

    #[test]
    fn sizes_feed_size_bars_and_the_disk_map() {
        let (tmp, mut app) = indexed_app();
        fs::write(tmp.path().join("beta/blob.bin"), [0u8; 2000]).unwrap();
        pump_until(&mut app, |a| {
            a.explorer
                .current_sizes()
                .is_some_and(|s| s.get("beta") == Some(2000))
        });
        let sizes = app.explorer.current_sizes().unwrap();
        assert_eq!(sizes.get("alpha"), Some(3));
        assert_eq!(sizes.get("readme.md"), Some(2));

        app.dispatch(Action::DiskMap);
        frames(&mut app, 2);
        let blocks = disk_map::blocks(&app.explorer).unwrap();
        assert_eq!(blocks[0].name, "beta");
        app.dispatch(Action::ToggleSizeBars);
        assert!(!app.explorer.size_bars);

        // The nested map reaches files inside folders.
        for _ in 0..200 {
            app.pump();
            frames(&mut app, 1);
            if !app.nested_map.cells().is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let cells = app.nested_map.cells();
        let blob = cells.iter().position(|c| &*c.name == "blob.bin").unwrap();
        assert_eq!(
            ferrite_core::treemap::names(cells, blob),
            ["beta", "blob.bin"]
        );
        frames(&mut app, 1);

        // The type panel totals the folder per extension.
        pump_until(&mut app, |a| !a.disk_types.totals.is_empty());
        let keys: Vec<_> = app
            .disk_types
            .totals
            .iter()
            .map(|t| (t.key.as_str(), t.size))
            .collect();
        assert_eq!(keys, [("bin", 2000), ("pdf", 3), ("md", 2)]);
        frames(&mut app, 1);
        app.disk_types.highlight = Some("bin".into());
        frames(&mut app, 1);
        app.dispatch(Action::Cancel);
        assert!(app.disk_map_active, "Esc first clears the highlight");
        assert!(app.disk_types.highlight.is_none());
        app.dispatch(Action::Cancel);
        assert!(!app.disk_map_active);
        frames(&mut app, 1);
    }

    #[test]
    fn disk_map_snapshots_sizes_and_shows_changes() {
        let (tmp, mut app) = indexed_app();
        let file = tmp.path().join("space_history.toml");
        app.set_space_history(Default::default(), Some(file.clone()));
        app.dispatch(Action::DiskMap);
        fs::write(tmp.path().join("beta/blob.bin"), [0u8; 2000]).unwrap();
        pump_until(&mut app, |a| {
            a.explorer
                .current_sizes()
                .is_some_and(|s| s.complete && s.get("beta") == Some(2000))
        });
        pump_until(&mut app, |_| file.exists());
        let saved = ferrite_core::space_history::SpaceHistory::from_toml(
            &fs::read_to_string(&file).unwrap(),
        )
        .unwrap();
        assert_eq!(saved.folder.len(), 1);
        assert_eq!(saved.folder[0].snapshots[0].sizes.get("alpha"), Some(&3));
        assert_eq!(saved, app.space_history, "one snapshot a day");

        // Pretend the snapshot is from two days ago, when beta was smaller.
        let dir = app.explorer.current.dir.clone().unwrap();
        let snap = &mut app.space_history.folder[0].snapshots[0];
        snap.time -= 2 * 86_400;
        snap.sizes.insert("beta".into(), 500);
        let base = app.space_history.baseline(&dir, now_secs()).unwrap();
        let now = &app.explorer.current_sizes().unwrap().children;
        let changes = ferrite_core::space_history::changes(base, now);
        assert_eq!(changes[0].name, "beta");
        assert_eq!(disk_map::signed_size(changes[0].delta()), "+1.5 KB");
        app.dispatch(Action::DiskChanges);
        assert!(app.disk_types.changes && app.disk_map_active);
        frames(&mut app, 2);
        app.dispatch(Action::DiskChanges);
        assert!(!app.disk_types.changes);
    }

    #[test]
    fn git_status_reaches_badges_and_the_path_bar() {
        let tmp = tree();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(tmp.path())
                .output()
                .is_ok_and(|o| o.status.success())
        };
        if !git(&["init", "-q", "-b", "trunk"]) {
            return; // git not installed
        }
        let mut app = app_at(tmp.path());
        pump_until(&mut app, |a| a.explorer.git.is_some());
        let git = app.explorer.git.clone().unwrap();
        assert_eq!(
            git.badge(&tmp.path().join("readme.md")),
            Some(ferrite_index::git::Badge::Added)
        );
        app.sync_shell();
        assert_eq!(app.shell.path_extra.as_deref(), Some("trunk"));
        frames(&mut app, 1);
    }

    /// Navigating a real tree through the whole app (input, panes, preview,
    /// status) must stay inside the 16 ms frame budget. Enforced in release
    /// builds: `cargo test --release -p ferrite-ui navigation_frame_budget`.
    #[test]
    fn navigation_frame_budget() {
        let tmp = tempfile::tempdir().unwrap();
        ferrite_core::testdata::generate_flat_folder(tmp.path(), 3000).unwrap();
        for d in 0..20 {
            let dir = tmp.path().join(format!("folder-{d:02}"));
            fs::create_dir(&dir).unwrap();
            for f in 0..50 {
                fs::write(dir.join(format!("note-{f}.rs")), "fn main() {}\n").unwrap();
            }
        }
        let mut app = app_at(tmp.path());
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1240.0, 740.0))),
            ..Default::default()
        };
        let frame = |app: &mut FerriteApp| {
            let start = Instant::now();
            let out = ctx.run_ui(input.clone(), |ui| app.ui(ui));
            let _ = ctx.tessellate(out.shapes, out.pixels_per_point);
            start.elapsed()
        };
        for _ in 0..3 {
            frame(&mut app);
        }
        let steps = [
            Action::MoveDown,
            Action::Open,
            Action::MoveDown,
            Action::Parent,
            Action::PageDown,
        ];
        let mut worst = std::time::Duration::ZERO;
        for i in 0..150 {
            app.dispatch(steps[i % steps.len()]);
            worst = worst.max(frame(&mut app));
        }
        let summary = app.frames.summary().unwrap();
        println!("navigation: {summary:?}, worst with tessellation {worst:?}");
        if !cfg!(debug_assertions) {
            assert!(worst < perf::BUDGET, "worst frame {worst:?}");
        }
    }

    #[test]
    fn config_files_apply_and_report_errors() {
        let tmp = tree();
        let mut app = app_at(tmp.path());
        app.apply_config(
            "keys.toml",
            "[keys]\nsearch = \"ctrl+f\"\nbogus = [\"x\"]\n",
        );
        let search = app.keymap.shortcut(Action::Search).unwrap();
        assert_eq!(
            search.label(),
            crate::keymap::Chord::parse("ctrl+f").unwrap().label()
        );
        assert!(app.toasts.last().unwrap().contains("bogus"));

        app.apply_config("theme.toml", "[colors]\nember = \"#010203\"\n");
        assert_eq!(theme::ember(), egui::Color32::from_rgb(1, 2, 3));
        assert!(app.visuals_dirty);
        frames(&mut app, 1);
        assert!(!app.visuals_dirty);
        app.apply_config("theme.toml", "[colors]\nember = \"#010203\"\n");
        app.apply_config("theme.toml", "");
        assert_eq!(app.toasts.last(), Some("Reloaded theme.toml"));
        assert_eq!(theme::ember(), theme::Palette::DEFAULT.ember);
    }

    #[test]
    fn plugins_add_commands_and_previews() {
        let tmp = tree();
        fs::write(tmp.path().join("data.csv"), "a,b\n1,2\n").unwrap();
        let plugins = tempfile::tempdir().unwrap();
        fs::write(
            plugins.path().join("example.lua"),
            include_str!("../../../assets/plugins/example.lua"),
        )
        .unwrap();
        let mut app = app_at(tmp.path());
        app.set_plugins(PluginHost::start(plugins.path().to_path_buf(), || {}));
        pump_until(&mut app, |a| !a.plugin_commands.is_empty());
        assert!(app.plugin_commands.iter().any(|c| c.id == "count_lines"));

        app.explorer.perform(Action::Last); // readme.md
        app.run_plugin("count_lines");
        pump_until(&mut app, |a| a.toasts.last() == Some("1 line in 1 file"));

        app.explorer.perform(Action::MoveUp); // data.csv
        pump_until(&mut app, |a| {
            a.explorer
                .preview
                .as_ref()
                .and_then(|p| p.content.as_deref())
                .is_some_and(|c| matches!(c, ferrite_preview::Preview::Code { language, .. } if language == "Table"))
        });
    }

    #[test]
    fn plugin_file_operations_are_undoable_and_menus_filter_by_when() {
        let (tmp, _trash, mut app) = app_with_trash();
        let plugins = tempfile::tempdir().unwrap();
        fs::write(
            plugins.path().join("bin.lua"),
            r#"ferrite.command { id = "bin_md", title = "Trash Markdown",
                 when = { extensions = { "md" } },
                 run = function(ctx) ferrite.trash(ctx.selected) end }"#,
        )
        .unwrap();
        app.set_plugins(PluginHost::start(plugins.path().to_path_buf(), || {}));
        pump_until(&mut app, |a| !a.plugin_commands.is_empty());
        // alpha (a folder) is selected: the command doesn't fit.
        assert!(app.plugin_commands_for_selection(true).is_empty());
        app.explorer.perform(Action::Last); // readme.md
        assert_eq!(app.plugin_commands_for_selection(true).len(), 1);
        app.open_context_menu(egui::Pos2::ZERO, true);
        let menu = app.context_menu.take().unwrap();
        assert_eq!(
            menu.plugins,
            [("bin_md".to_owned(), "Trash Markdown".to_owned())]
        );

        app.run_plugin("bin_md");
        pump_until(&mut app, |a| {
            !a.current_names().contains(&"readme.md".to_owned())
        });
        assert!(!tmp.path().join("readme.md").exists());
        app.dispatch(Action::Undo);
        app.settle();
        assert!(tmp.path().join("readme.md").exists());
    }

    #[test]
    fn keys_toml_binds_plugin_commands() {
        let tmp = tree();
        let plugins = tempfile::tempdir().unwrap();
        fs::write(
            plugins.path().join("example.lua"),
            include_str!("../../../assets/plugins/example.lua"),
        )
        .unwrap();
        let mut app = app_at(tmp.path());
        app.apply_config(
            "keys.toml",
            "[keys]\nplugin.count_lines = \"ctrl+alt+c\"\nplugin.later = \"ctrl+alt+l\"\n",
        );
        assert!(
            app.toasts.last().is_none(),
            "no warning before plugins load"
        );
        app.set_plugins(PluginHost::start(plugins.path().to_path_buf(), || {}));
        pump_until(&mut app, |a| !a.plugin_commands.is_empty());
        assert_eq!(
            app.toasts.last(),
            Some("keys.toml: no plugin command for plugin.later")
        );

        app.explorer.perform(Action::Last); // readme.md
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1240.0, 740.0))),
            events: vec![egui::Event::Key {
                key: Key::C,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::COMMAND | Modifiers::ALT,
            }],
            ..Default::default()
        };
        let _ = ctx.run_ui(input, |ui| app.ui(ui));
        pump_until(&mut app, |a| a.toasts.last() == Some("1 line in 1 file"));
    }

    #[test]
    fn config_toml_roots_reindex_and_swap_when_done() {
        let tmp = tree();
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        fs::write(first.path().join("first-only.txt"), "1").unwrap();
        fs::write(second.path().join("second-only.txt"), "2").unwrap();
        let mut app = app_at(tmp.path());
        let started = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = Arc::clone(&started);
        app.set_index_roots(
            vec![first.path().to_path_buf()],
            vec![first.path().to_path_buf()],
            move |roots, skip| {
                log.lock().unwrap().push(roots.clone());
                let options = ferrite_index::crawl::CrawlOptions::new(roots).skipping(skip);
                IndexHandle::start(options, || {})
            },
        );
        pump_until(&mut app, |a| a.index_status.done);

        app.apply_config("config.toml", "[index]\nroots = []\n");
        assert_eq!(started.lock().unwrap().len(), 1, "same roots: no restart");
        let toml = format!(
            "[index]\nroots = [{:?}]\n",
            second.path().to_string_lossy().replace('\\', "/")
        );
        app.apply_config("config.toml", &toml);
        assert_eq!(started.lock().unwrap().len(), 2);
        assert!(app.next_index.is_some() && app.index.is_some());
        pump_until(&mut app, |a| a.next_index.is_none());
        assert!(app.toasts.last().unwrap().starts_with("Index ready"));

        app.dispatch(Action::Search);
        let search = app.search.as_mut().unwrap();
        search.query = "second-only".into();
        search.refresh(app.index.as_mut().unwrap(), false);
        pump_until(&mut app, |a| {
            a.search
                .as_ref()
                .is_some_and(|s| s.results.iter().any(|h| h.name == "second-only.txt"))
        });
        app.apply_config("config.toml", "[index]\nroots = 3\n");
        assert_eq!(
            started.lock().unwrap().len(),
            2,
            "a broken file changes nothing"
        );
        app.apply_config("config.toml", &format!("{toml}skip = [\"tmp\"]\n"));
        assert_eq!(
            started.lock().unwrap().len(),
            3,
            "a new skip list re-indexes"
        );
        assert_eq!(app.index_skip, ["tmp"]);
    }

    #[test]
    fn checksums_switch_algorithms_and_compare_with_a_pasted_hash() {
        let tmp = tree();
        fs::write(tmp.path().join("readme.md"), "abc").unwrap();
        let mut app = app_at(tmp.path());
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let frame = |app: &mut FerriteApp, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1240.0, 740.0))),
                events,
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| app.ui(ui));
        };
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        app.dispatch(Action::First);
        app.dispatch(Action::Checksum);
        assert!(app.checksum.is_none(), "folders have no checksum");
        assert_eq!(app.toasts.last(), Some("Select a file first"));

        app.dispatch(Action::Last); // readme.md
        app.dispatch(Action::Checksum);
        let wait = |app: &mut FerriteApp| {
            let start = Instant::now();
            while !app.checksum.as_ref().unwrap().finished() {
                assert!(start.elapsed().as_secs() < 10);
                frame(app, vec![]);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            app.checksum.as_mut().unwrap().hashes()
        };
        let sha = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(wait(&mut app), [Some(Ok(sha.to_owned()))]);
        assert_eq!(
            app.checksum.as_ref().unwrap().listing(),
            format!("{sha}  readme.md\n")
        );

        frame(&mut app, vec![key(Key::Num3)]);
        assert_eq!(app.checksum.as_ref().unwrap().algo, Algo::Md5);
        let md5 = "900150983cd24fb0d6963f7d28e17f72";
        assert_eq!(wait(&mut app), [Some(Ok(md5.to_owned()))]);
        frame(
            &mut app,
            vec![egui::Event::Paste(format!(
                "{}  readme.md",
                md5.to_uppercase()
            ))],
        );
        assert_eq!(app.checksum.as_ref().unwrap().matches(), [0]);
        frame(&mut app, vec![egui::Event::Paste("nope".into())]);
        assert!(app.checksum.as_ref().unwrap().matches().is_empty());

        frame(&mut app, vec![key(Key::Escape)]);
        assert!(app.checksum.is_none());
        assert_eq!(selected(&app), "readme.md", "Esc only closed the popup");
    }

    #[test]
    fn previous_versions_restore_copy_and_undo() {
        use ferrite_core::previous_versions::Stores;
        let (tmp, _trash, mut app) = app_with_trash();
        let shadow = tempfile::tempdir().unwrap();
        fs::write(shadow.path().join("readme.md"), "hello before").unwrap();
        let readme = tmp.path().join("readme.md");
        let text = || fs::read_to_string(&readme).unwrap();
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let frame = |app: &mut FerriteApp, pressed: Option<Key>| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1240.0, 740.0))),
                events: pressed
                    .map(|key| egui::Event::Key {
                        key,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: Modifiers::NONE,
                    })
                    .into_iter()
                    .collect(),
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| app.ui(ui));
        };
        let open = |app: &mut FerriteApp| {
            let stores = Stores {
                volume: tmp.path().to_path_buf(),
                shadows: vec![(7, shadow.path().to_path_buf())],
                history: Vec::new(),
            };
            app.versions = Some(VersionsView::with_stores(
                readme.clone(),
                Arc::new(|| {}),
                move |_| stores,
            ));
            let start = Instant::now();
            while !app.versions.as_ref().unwrap().is_ready() {
                assert!(start.elapsed().as_secs() < 10);
                frame(app, None);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };

        app.dispatch(Action::Last); // readme.md
        open(&mut app);
        frame(&mut app, Some(Key::Enter));
        assert!(app.versions.is_none());
        app.settle();
        assert_eq!(text(), "hello before");
        assert!(app.toasts.last().unwrap().starts_with("Restored readme.md"));
        assert_eq!(selected(&app), "readme.md");
        app.dispatch(Action::Undo);
        app.settle();
        assert_eq!(text(), "hi");

        open(&mut app);
        frame(&mut app, Some(Key::C));
        app.settle();
        assert_eq!(text(), "hi");
        assert!(selected(&app).starts_with("readme ("), "{}", selected(&app));

        open(&mut app);
        frame(&mut app, Some(Key::Escape));
        assert!(app.versions.is_none());
    }

    #[test]
    fn tags_toggle_follow_renames_and_filter_search() {
        let tmp = tree();
        let cfg = tempfile::tempdir().unwrap();
        let file = cfg.path().join("tags.toml");
        let mut app = app_at(tmp.path());
        app.set_tags(Tags::default(), Some(file.clone()));
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let frame = |app: &mut FerriteApp, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1240.0, 740.0))),
                events,
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| app.ui(ui));
        };
        frame(&mut app, vec![]);
        app.dispatch(Action::Last); // readme.md
        app.dispatch(Action::Tag);
        frame(&mut app, vec![egui::Event::Text("r".into())]);
        let readme = tmp.path().join("readme.md");
        assert!(app.tags.has(&readme, "review"));
        assert!(app.explorer.tags.has(&readme, "review"), "rows see it");
        assert_eq!(
            app.toasts.last(),
            Some("Tagged 1 item \u{201c}review\u{201d}")
        );
        pump_until(&mut app, |_| {
            fs::read_to_string(&file)
                .ok()
                .and_then(|t| Tags::from_toml(&t).ok())
                .is_some_and(|t| t.has(&readme, "review"))
        });

        let notes = tmp.path().join("notes.md");
        app.file_ops.request(Request::Run {
            ops: vec![Op::Move {
                from: readme.clone(),
                to: notes.clone(),
            }],
            label: None,
            select: None,
        });
        app.settle();
        pump_until(&mut app, |a| a.tags.has(&notes, "review"));
        assert!(!app.tags.has(&readme, "review"));
        app.dispatch(Action::Undo);
        pump_until(&mut app, |a| a.tags.has(&readme, "review"));

        app.set_index(IndexHandle::start(
            ferrite_index::crawl::CrawlOptions::new(vec![tmp.path().to_path_buf()]),
            || {},
        ));
        pump_until(&mut app, |a| a.index_status.done);
        app.dispatch(Action::Search);
        let search = app.search.as_mut().unwrap();
        search.query = "tag:Review".into();
        search.refresh(app.index.as_mut().unwrap(), false);
        pump_until(&mut app, |a| {
            a.search.as_ref().is_some_and(|s| s.total == 1)
        });
        assert_eq!(app.search.as_ref().unwrap().results[0].path, readme);

        app.dispatch(Action::Cancel);
        app.search = None;
        app.dispatch(Action::Tag);
        frame(&mut app, vec![egui::Event::Text("x".into())]);
        assert!(app.tags.is_empty());
    }

    #[test]
    fn dragging_the_pane_gap_resizes_the_split() {
        let tmp = tree();
        let mut app = app_at(tmp.path());
        app.dispatch(Action::SplitVertical);
        app.settle();
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let frame = |app: &mut FerriteApp, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1240.0, 740.0))),
                events,
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| app.ui(ui));
        };
        let ratio = |app: &FerriteApp| match &app.tabs[app.active_tab].root {
            Node::Split { ratio, .. } => *ratio,
            Node::Leaf { .. } => panic!("not split"),
        };
        frame(&mut app, vec![]);
        frame(&mut app, vec![]);
        let pane_rects: Vec<Rect> = app
            .zones
            .iter()
            .map(|(_, z)| z.iter().map(|d| d.rect).reduce(|a, b| a.union(b)).unwrap())
            .collect();
        assert_eq!(pane_rects.len(), 2);
        let gap_x = (pane_rects[0].right() + pane_rects[1].left()) / 2.0;
        let y = pane_rects[0].center().y;
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(&mut app, vec![egui::Event::PointerMoved(pos2(gap_x, y))]);
        frame(&mut app, vec![button(pos2(gap_x, y), true)]);
        for step in 1..=10 {
            let x = gap_x - 30.0 * step as f32;
            frame(&mut app, vec![egui::Event::PointerMoved(pos2(x, y))]);
        }
        frame(&mut app, vec![button(pos2(gap_x - 300.0, y), false)]);
        let r = ratio(&app);
        assert!((0.1..0.4).contains(&r), "{r}");
        let saved = app.snapshot("w");
        assert!(
            matches!(saved.tabs[0].panes, Node::Split { ratio, .. } if (ratio - r).abs() < 1e-6),
            "workspaces keep the ratio"
        );
    }
}
