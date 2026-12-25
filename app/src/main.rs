//! Ferrite: a fast, keyboard-first file explorer.
//!
//! Usage: `ferrite [folder]` (defaults to the current folder). Explorer's
//! arguments work too (`/select,<file>`, `/root,<folder>`). A second launch
//! hands its folder to the running Ferrite, which opens it in a new tab;
//! `--new-window` starts another Ferrite instead.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::{Path, PathBuf};

use eframe::egui;
use ferrite_core::config;
use ferrite_core::config_watch::{self, ConfigWatcher};
use ferrite_core::frecency::Frecency;
use ferrite_core::settings::Settings;
use ferrite_core::tags::Tags;
use ferrite_core::ui_state::UiState;
use ferrite_core::workspace::Workspaces;
use ferrite_index::crawl::CrawlOptions;
use ferrite_index::service::IndexHandle;
use ferrite_plugins::PluginHost;
use ferrite_ui::app::FerriteApp;
use ferrite_ui::keymap::Keymap;
use ferrite_ui::theme;

fn main() -> eframe::Result {
    // The elevated helper (Retry as administrator) runs one batch and exits.
    let args: Vec<String> = std::env::args().collect();
    if let Some(code) = ferrite_core::elevate::helper_main(&args) {
        std::process::exit(code);
    }
    if let Some(code) = ferrite_index::admin_scan::helper_main(&args) {
        std::process::exit(code);
    }
    let logs = logs_dir();
    if let Some(dir) = &logs {
        ferrite_core::logging::init(dir, ferrite_core::logging::level_from_env());
        ferrite_core::logging::install_panic_hook(dir);
        log::info!("Ferrite {} starting", env!("CARGO_PKG_VERSION"));
    }
    let crash = logs
        .as_deref()
        .and_then(ferrite_core::logging::take_crash_report);
    // The configured language replaces this once config.toml is read.
    ferrite_ui::i18n::set_language("auto");
    let home = std::env::home_dir();
    let config_dir = debug_env("CONFIG_DIR").or_else(config::config_dir);
    let settings = config_dir.as_deref().map(load_settings).unwrap_or_default();
    let new_window = args.iter().skip(1).any(|a| a == "--new-window");
    let rest: Vec<String> = args
        .iter()
        .skip(1)
        .filter(|a| *a != "--new-window")
        .cloned()
        .collect();
    let cwd = std::env::current_dir().unwrap_or_default();
    let request = ferrite_core::launch::parse(&rest).resolve(&cwd, |p| p.is_file());
    // Scripted debug runs (FERRITE_ACTIONS) always get their own window.
    let single = settings.general.single_instance
        && !new_window
        && !(cfg!(debug_assertions) && std::env::var_os("FERRITE_ACTIONS").is_some());
    let channel = ferrite_core::instance::name(
        debug_env("CONFIG_DIR")
            .or_else(config::config_dir)
            .as_deref(),
    );
    if single && ferrite_core::instance::send(&channel, &request.to_line()) {
        return Ok(());
    }
    let start = request
        .dir
        .clone()
        .or_else(|| {
            let folder = &settings.general.start_folder;
            (!new_window && folder.is_dir()).then(|| folder.clone())
        })
        .unwrap_or_else(|| start_dir(home.as_ref()));
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Ferrite")
            .with_app_id("ferrite")
            .with_inner_size([1240.0, 740.0])
            .with_min_inner_size([720.0, 420.0])
            .with_decorations(false)
            .with_transparent(true),
        ..Default::default()
    };
    eframe::run_native(
        "Ferrite",
        options,
        Box::new(move |cc| {
            install_remote();
            theme::apply(&cc.egui_ctx);
            theme::set_reduce_motion(ferrite_core::accessibility::reduce_motion());
            install_window_frame(cc);
            let ctx = cc.egui_ctx.clone();
            let waker = ctx.clone();
            let fallback = vec![home.clone().unwrap_or_else(|| start.clone())];
            let mut app = FerriteApp::new(move || ctx.request_repaint(), start, home);
            if request.select.is_some() {
                app.open_request(request, false);
            }
            if single {
                serve_launches(&mut app, &channel, &cc.egui_ctx);
            }
            if let Some(dir) = &config_dir {
                setup_config(&mut app, dir, &cc.egui_ctx);
            }
            let waker = move || waker.request_repaint();
            // Kept apart from the real one when testing with another config.
            let index_file = debug_env("CONFIG_DIR")
                .or_else(config::data_dir)
                .map(|d| d.join("index.bin"));
            match debug_env("INDEX_ROOT") {
                Some(root) => app.set_index(IndexHandle::start(
                    CrawlOptions::new(vec![root]).cached_in(index_file),
                    waker,
                )),
                None => {
                    let waker = std::sync::Arc::new(waker);
                    app.set_index_roots(
                        settings.roots_or(&fallback),
                        fallback,
                        move |roots, skip| {
                            let waker = std::sync::Arc::clone(&waker);
                            let options = CrawlOptions::new(roots)
                                .skipping(skip)
                                .cached_in(index_file.clone());
                            IndexHandle::start(options, move || waker())
                        },
                    );
                }
            }
            let (history, file) = load_state(
                "space_history.toml",
                ferrite_core::space_history::SpaceHistory::from_toml,
            );
            app.set_space_history(history, file);
            let (frecency, file) = load_state("frecency.toml", Frecency::from_toml);
            app.set_frecency(frecency, file);
            let (tags, file) = load_state("tags.toml", Tags::from_toml);
            app.set_tags(tags, file);
            let (workspaces, file) = load_state("workspaces.toml", Workspaces::from_toml);
            app.set_workspaces(workspaces, file);
            let (mut ui_state, file) = load_state("ui.toml", UiState::from_toml);
            let gone = ui_state.drop_missing_marks();
            app.set_ui_state(ui_state, file);
            if !gone.is_empty() {
                app.mark_ui_state_changed();
                app.toasts.info(format!(
                    "Removed marks whose files are gone: {}",
                    gone.join(", ")
                ));
            }
            if let Some(dir) = debug_env("CONFIG_DIR").or_else(config::data_dir) {
                app.set_journal_dir(dir.join("journal"));
                ferrite_ui::thumbs::set_cache_dir(dir.join("thumbs"));
            }
            if let Some(report) = &crash {
                app.toasts.error(format!(
                    "Ferrite closed unexpectedly last time. Details: {}",
                    report.display()
                ));
            }
            if cfg!(debug_assertions)
                && let Ok(ids) = std::env::var("FERRITE_ACTIONS")
            {
                app.queue_actions(&ids);
            }
            Ok(Box::new(App(app)))
        }),
    )
}

/// Lets paths like `sftp://me@host` and `s3://bucket` open.
#[cfg(feature = "remote")]
fn install_remote() {
    if let Some(env) = ferrite_remote::Env::of_user() {
        let remotes = ferrite_remote::Remotes::new(env);
        ferrite_core::remote::install(std::sync::Arc::new(remotes));
    }
}

#[cfg(not(feature = "remote"))]
fn install_remote() {}

/// Windows: Snap Layouts on our maximize button and the system menu
/// (Alt+Space, right-click on the title bar) for the frameless window.
fn install_window_frame(cc: &eframe::CreationContext<'_>) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(handle) = cc.window_handle() else {
        return;
    };
    if let RawWindowHandle::Win32(win) = handle.as_raw() {
        let ctx = cc.egui_ctx.clone();
        let repaint = std::sync::Arc::new(move || ctx.request_repaint());
        ferrite_core::window_frame::install(win.hwnd.get(), repaint);
    }
}

/// Listens for later launches; each one opens a tab and raises the window.
fn serve_launches(app: &mut FerriteApp, channel: &str, ctx: &egui::Context) {
    let (tx, rx) = crossbeam_channel::unbounded();
    let ctx = ctx.clone();
    let serving = ferrite_core::instance::serve(channel, move |line| {
        let _ = tx.send(ferrite_core::launch::Request::from_line(&line));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        ctx.request_repaint();
    });
    if serving {
        app.set_launch_requests(rx);
    }
}

/// Where to start without a folder argument: the working directory, else home.
/// (Reading the working directory is process state, not disk I/O.)
fn start_dir(home: Option<&PathBuf>) -> PathBuf {
    std::env::current_dir()
        .ok()
        .or_else(|| home.cloned())
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Where `ferrite.log` and crash reports go (`logs` in the data dir; in
/// debug builds under `FERRITE_CONFIG_DIR` when that is set).
fn logs_dir() -> Option<PathBuf> {
    debug_env("CONFIG_DIR")
        .or_else(config::data_dir)
        .map(|d| d.join("logs"))
}

/// Debug builds accept `FERRITE_<NAME>` overrides for scripted checks.
fn debug_env(name: &str) -> Option<PathBuf> {
    cfg!(debug_assertions)
        .then(|| std::env::var_os(format!("FERRITE_{name}")))
        .flatten()
        .map(PathBuf::from)
}

const EXAMPLE_PLUGIN: &str = include_str!("../../assets/plugins/example.lua");

/// First run: writes the default config files and the example plugin.
/// Then applies theme and keys, starts hot reload and the plugin host.
/// Runs once before the first frame, so reading files here is fine.
fn setup_config(app: &mut FerriteApp, dir: &Path, ctx: &egui::Context) {
    let first_run = !dir.join("keys.toml").exists();
    app.keys_file = Some(dir.join("keys.toml"));
    let defaults = [
        ("theme.toml", theme::Palette::default_toml()),
        ("keys.toml", Keymap::default_toml()),
        ("config.toml", Settings::default_toml().to_owned()),
    ];
    for (name, text) in &defaults {
        if let Err(err) = config_watch::ensure_file(dir, name, text) {
            log::warn!("could not write {name}: {err}");
        }
    }
    let plugins = dir.join("plugins");
    if !plugins.exists()
        && let Err(err) = config_watch::ensure_file(&plugins, "example.lua", EXAMPLE_PLUGIN)
    {
        log::warn!("could not write the example plugin: {err}");
    }
    for name in ["theme.toml", "keys.toml", "config.toml"] {
        if let Ok(text) = std::fs::read_to_string(dir.join(name)) {
            app.apply_config(name, &text);
        }
    }
    let waker = ctx.clone();
    match ConfigWatcher::start(
        dir,
        &["theme.toml", "keys.toml", "config.toml"],
        move || waker.request_repaint(),
    ) {
        Ok(watcher) => app.set_config_watcher(watcher),
        Err(err) => log::warn!("config hot reload is off: {err}"),
    }
    let waker = ctx.clone();
    let settings = app.plugin_settings().clone();
    app.set_plugins(PluginHost::start_configured(plugins, settings, move || {
        waker.request_repaint()
    }));
    if first_run {
        // Vim-style or Windows-style keys: asked once, changeable later.
        app.dispatch(ferrite_ui::actions::Action::KeyPreset);
    }
}

fn load_settings(dir: &Path) -> Settings {
    load_state_in(dir, "config.toml", Settings::from_toml).0
}

/// Frecency from the config dir. Read once at startup, before the first
/// frame, so it never blocks the UI loop.
/// Reads `name` from the config dir (startup only, before the first
/// frame). A missing or broken file gives the default; the path is returned
/// so the app can save there.
fn load_state<T: Default, E: std::fmt::Display>(
    name: &str,
    parse: impl Fn(&str) -> Result<T, E>,
) -> (T, Option<PathBuf>) {
    match debug_env("CONFIG_DIR").or_else(config::config_dir) {
        Some(dir) => load_state_in(&dir, name, parse),
        None => (T::default(), None),
    }
}

fn load_state_in<T: Default, E: std::fmt::Display>(
    dir: &Path,
    name: &str,
    parse: impl Fn(&str) -> Result<T, E>,
) -> (T, Option<PathBuf>) {
    let file = dir.join(name);
    let value = match std::fs::read_to_string(&file) {
        Ok(text) => parse(&text).unwrap_or_else(|err| {
            log::warn!("ignoring {}: {err}", file.display());
            T::default()
        }),
        Err(_) => T::default(),
    };
    (value, Some(file))
}

struct App(FerriteApp);

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.0.ui(ui);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.0.save_now();
    }

    /// Fully transparent so the window's rounded corners show the desktop.
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }
}
