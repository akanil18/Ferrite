//! Ferrite: a fast, keyboard-first file explorer.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui;
use ferrite_ui::chrome::{self, Shell};
use ferrite_ui::theme;

fn main() -> eframe::Result {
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
        Box::new(|cc| Ok(Box::new(FerriteApp::new(&cc.egui_ctx)))),
    )
}

struct FerriteApp {
    shell: Shell,
}

impl FerriteApp {
    fn new(ctx: &egui::Context) -> Self {
        theme::apply(ctx);
        Self {
            shell: Shell {
                tabs: vec!["Home".to_owned()],
                active_tab: 0,
                breadcrumb: start_breadcrumb(),
                ..Default::default()
            },
        }
    }
}

/// Breadcrumb for the folder Ferrite starts in. Reading the working directory
/// is a process-state lookup, not disk I/O, so it is fine at startup.
fn start_breadcrumb() -> Vec<String> {
    let home = std::env::home_dir();
    let start = std::env::current_dir()
        .ok()
        .or_else(|| home.clone())
        .unwrap_or_default();
    ferrite_core::paths::breadcrumb(&start, home.as_deref())
}

impl eframe::App for FerriteApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        chrome::show(ui, &self.shell, |_body| {});
    }

    /// Fully transparent so the window's rounded corners show the desktop.
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }
}
