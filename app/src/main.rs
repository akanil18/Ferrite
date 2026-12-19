//! Ferrite: a fast, keyboard-first file explorer.
//!
//! Usage: `ferrite [folder]` (defaults to the current folder).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;

use eframe::egui;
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
            let mut app = FerriteApp::new(move || ctx.request_repaint(), start, home);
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

struct App(FerriteApp);

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.0.ui(ui);
    }

    /// Fully transparent so the window's rounded corners show the desktop.
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }
}
