//! Ferrite: a fast, keyboard-first file explorer.
//!
//! Usage: `ferrite [folder]` (defaults to the current folder).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::{Path, PathBuf};

use eframe::egui;
use ferrite_core::config;
use ferrite_core::config_watch::{self, ConfigWatcher};
use ferrite_core::frecency::Frecency;
use ferrite_core::ui_state::UiState;
use ferrite_core::workspace::Workspaces;
use ferrite_index::crawl::CrawlOptions;
use ferrite_index::service::IndexHandle;
use ferrite_plugins::PluginHost;
use ferrite_ui::app::FerriteApp;
use ferrite_ui::keymap::Keymap;
use ferrite_ui::theme;

fn main() -> eframe::Result {
    let logs = logs_dir();
    if let Some(dir) = &logs {
        ferrite_core::logging::init(dir, ferrite_core::logging::level_from_env());
        ferrite_core::logging::install_panic_hook(dir);
        log::info!("Ferrite {} starting", env!("CARGO_PKG_VERSION"));
    }
    let crash = logs
        .as_deref()
        .and_then(ferrite_core::logging::take_crash_report);
    let home = std::env::home_dir();
    let start = start_dir(home.as_ref());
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
            theme::apply(&cc.egui_ctx);
            let ctx = cc.egui_ctx.clone();
            let waker = ctx.clone();
            let config_dir = debug_env("CONFIG_DIR").or_else(config::config_dir);
            let settings = config_dir.as_deref().map(load_settings).unwrap_or_default();
            let roots = index_roots(home.as_ref(), &start, &settings);
            let mut app = FerriteApp::new(move || ctx.request_repaint(), start, home);
            if let Some(dir) = &config_dir {
                setup_config(&mut app, dir, &cc.egui_ctx);
            }
            let index =
                IndexHandle::start(CrawlOptions::new(roots), move || waker.request_repaint());
            app.set_index(index);
            let (frecency, file) = load_state("frecency.toml", Frecency::from_toml);
            app.set_frecency(frecency, file);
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

/// The folder from the command line, else the working directory, else home.
/// (Reading the working directory is process state, not disk I/O.)
fn start_dir(home: Option<&PathBuf>) -> PathBuf {
    std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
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

/// Folders to index: `config.toml`'s `[index] roots`, else home, else the
/// start folder.
fn index_roots(home: Option<&PathBuf>, start: &Path, settings: &Settings) -> Vec<PathBuf> {
    if let Some(root) = debug_env("INDEX_ROOT") {
        return vec![root];
    }
    if !settings.index.roots.is_empty() {
        return settings.index.roots.clone();
    }
    vec![home.cloned().unwrap_or_else(|| start.to_path_buf())]
}

const EXAMPLE_PLUGIN: &str = include_str!("../../assets/plugins/example.lua");

/// First run: writes the default config files and the example plugin.
/// Then applies theme and keys, starts hot reload and the plugin host.
/// Runs once before the first frame, so reading files here is fine.
fn setup_config(app: &mut FerriteApp, dir: &Path, ctx: &egui::Context) {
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
    for name in ["theme.toml", "keys.toml"] {
        if let Ok(text) = std::fs::read_to_string(dir.join(name)) {
            app.apply_config(name, &text);
        }
    }
    let waker = ctx.clone();
    match ConfigWatcher::start(dir, &["theme.toml", "keys.toml"], move || {
        waker.request_repaint()
    }) {
        Ok(watcher) => app.set_config_watcher(watcher),
        Err(err) => log::warn!("config hot reload is off: {err}"),
    }
    let waker = ctx.clone();
    app.set_plugins(PluginHost::start(plugins, move || waker.request_repaint()));
}

/// `config.toml`: settings read at startup.
#[derive(Default, serde::Deserialize)]
struct Settings {
    #[serde(default)]
    index: IndexSettings,
}

#[derive(Default, serde::Deserialize)]
struct IndexSettings {
    #[serde(default)]
    roots: Vec<PathBuf>,
}

impl Settings {
    fn default_toml() -> &'static str {
        "# Ferrite settings. Changes here apply the next time Ferrite starts.\n\n\
         [index]\n\
         # Folders indexed for search, the timeline and folder sizes.\n\
         # Empty means your home folder. Example: roots = [\"D:/work\", \"E:/photos\"]\n\
         roots = []\n"
    }
}

fn load_settings(dir: &Path) -> Settings {
    load_state_in(dir, "config.toml", |text| toml::from_str::<Settings>(text)).0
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
