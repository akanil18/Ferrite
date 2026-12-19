//! Ferrite: a fast, keyboard-first file explorer.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;

use eframe::egui;
use ferrite_core::format::format_count;
use ferrite_ui::chrome::{self, Shell};
use ferrite_ui::explorer::{ColumnStatus, Explorer, view};
use ferrite_ui::keymap::Keymap;
use ferrite_ui::theme;
use ferrite_ui::workers::Workers;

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
    explorer: Explorer,
    keymap: Keymap,
    home: Option<PathBuf>,
    /// Folder the breadcrumb was last built for.
    shown_dir: Option<PathBuf>,
}

impl FerriteApp {
    fn new(ctx: &egui::Context) -> Self {
        theme::apply(ctx);
        let repaint = ctx.clone();
        let workers = Workers::new(move || repaint.request_repaint());
        let home = std::env::home_dir();
        Self {
            explorer: Explorer::new(workers, start_dir(home.as_ref())),
            shell: Shell::default(),
            keymap: Keymap::default(),
            home,
            shown_dir: None,
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        for action in ctx.input_mut(|i| self.keymap.take_actions(i)) {
            self.explorer.perform(action);
        }
    }

    /// Mirrors explorer state into the title, path and status bars.
    fn sync_shell(&mut self) {
        let current = &self.explorer.current;
        if current.dir != self.shown_dir {
            self.shown_dir = current.dir.clone();
            let crumbs = current
                .dir
                .as_deref()
                .map(|d| ferrite_core::paths::breadcrumb(d, self.home.as_deref()))
                .unwrap_or_default();
            self.shell.tabs = vec![crumbs.last().cloned().unwrap_or_default()];
            self.shell.breadcrumb = crumbs;
        }

        let count = format_count(current.entries.len(), "item", "items");
        self.shell.status = match &current.status {
            ColumnStatus::Loading => "Loading…".to_owned(),
            ColumnStatus::Streaming => format!("{count} so far…"),
            ColumnStatus::Failed(err) => format!("Can't read this folder: {err}"),
            ColumnStatus::Ready | ColumnStatus::Unused => {
                format!("{count}   ·   j/k move   h/l navigate")
            }
        };
        self.shell.busy = self.explorer.is_busy();
    }
}

/// Folder Ferrite starts in: the working directory, else home. Reading the
/// working directory is process state, not disk I/O.
fn start_dir(home: Option<&PathBuf>) -> PathBuf {
    std::env::current_dir()
        .ok()
        .or_else(|| home.cloned())
        .unwrap_or_else(|| PathBuf::from("/"))
}

impl eframe::App for FerriteApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.explorer.poll();
        self.handle_keys(&ctx);
        self.sync_shell();
        chrome::show(ui, &self.shell, |body| view::show(body, &mut self.explorer));
    }

    /// Fully transparent so the window's rounded corners show the desktop.
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }
}
