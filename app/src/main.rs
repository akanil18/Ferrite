//! Ferrite: a fast, keyboard-first file explorer.
//!
//! Usage: `ferrite [folder]` (defaults to the current folder).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;

use eframe::egui;
use ferrite_core::config;
use ferrite_core::frecency::Frecency;
use ferrite_core::workspace::Workspaces;
use ferrite_index::crawl::CrawlOptions;
use ferrite_index::service::IndexHandle;
use ferrite_ui::app::FerriteApp;
use ferrite_ui::theme;

fn main() -> eframe::Result {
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
            let roots = index_roots(home.as_ref(), &start);
            let mut app = FerriteApp::new(move || ctx.request_repaint(), start, home);
            let index =
                IndexHandle::start(CrawlOptions::new(roots), move || waker.request_repaint());
            app.set_index(index);
            let (frecency, file) = load_state("frecency.toml", Frecency::from_toml);
            app.set_frecency(frecency, file);
            let (workspaces, file) = load_state("workspaces.toml", Workspaces::from_toml);
            app.set_workspaces(workspaces, file);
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

/// Debug builds accept `FERRITE_<NAME>` overrides for scripted checks.
fn debug_env(name: &str) -> Option<PathBuf> {
    cfg!(debug_assertions)
        .then(|| std::env::var_os(format!("FERRITE_{name}")))
        .flatten()
        .map(PathBuf::from)
}

/// Folders to index: home (configurable from Phase 8), else the start folder.
fn index_roots(home: Option<&PathBuf>, start: &std::path::Path) -> Vec<PathBuf> {
    if let Some(root) = debug_env("INDEX_ROOT") {
        return vec![root];
    }
    vec![home.cloned().unwrap_or_else(|| start.to_path_buf())]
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
    let dir = debug_env("CONFIG_DIR").or_else(config::config_dir);
    let Some(file) = dir.map(|d| d.join(name)) else {
        return (T::default(), None);
    };
    let value = match std::fs::read_to_string(&file) {
        Ok(text) => parse(&text).unwrap_or_else(|err| {
            eprintln!("ferrite: ignoring {}: {err}", file.display());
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
