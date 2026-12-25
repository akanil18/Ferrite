//! Opening a folder in another Ferrite window.
//!
//! Each window is its own Ferrite process, started with the folder as its
//! argument. Starting it happens on a short-lived thread, so the UI never
//! waits for the OS.

use std::path::Path;

/// Opens `dir` in a new Ferrite window.
pub fn open(dir: &Path) {
    let dir = dir.to_path_buf();
    #[cfg(test)]
    OPENED.with(|o| o.borrow_mut().push(dir));
    #[cfg(not(test))]
    std::thread::spawn(move || {
        if let Err(err) = spawn(&dir) {
            log::warn!("new window for {}: {err}", dir.display());
        }
    });
}

#[cfg(not(test))]
fn spawn(dir: &Path) -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    // Not handed to this Ferrite as a new tab (single instance).
    std::process::Command::new(exe)
        .arg("--new-window")
        .arg(dir)
        .current_dir(dir)
        .spawn()
        .map(drop)
}

#[cfg(test)]
thread_local! {
    static OPENED: std::cell::RefCell<Vec<std::path::PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The folders tests asked to open in new windows, oldest first.
#[cfg(test)]
pub fn take_opened() -> Vec<std::path::PathBuf> {
    OPENED.with(|o| std::mem::take(&mut *o.borrow_mut()))
}

/// The tab dragged this far below the tab strip (or anywhere outside the
/// window) leaves for its own window.
pub const DETACH_DISTANCE: f32 = 48.0;

/// Whether a tab drag that ended at `pointer` (None: outside the window)
/// detaches it from a strip whose bottom edge is `strip_bottom`.
pub fn detaches(pointer: Option<egui::Pos2>, strip_bottom: f32, window: egui::Rect) -> bool {
    pointer.is_none_or(|p| !window.contains(p) || p.y > strip_bottom + DETACH_DISTANCE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_detach_when_dropped_well_below_the_strip_or_outside() {
        let window = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
        assert!(detaches(None, 58.0, window));
        assert!(detaches(Some(egui::pos2(100.0, 200.0)), 58.0, window));
        assert!(detaches(Some(egui::pos2(100.0, -20.0)), 58.0, window));
        assert!(!detaches(Some(egui::pos2(100.0, 70.0)), 58.0, window));
        assert!(!detaches(Some(egui::pos2(100.0, 30.0)), 58.0, window));
    }
}
