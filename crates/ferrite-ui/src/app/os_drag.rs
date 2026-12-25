//! Dragging files between Ferrite and other apps. Files dropped here are
//! copied (Shift moves them), as normal, undoable transfers. A drag that
//! leaves the window becomes a system drag other apps can take.

use std::path::PathBuf;

use crossbeam_channel::Receiver;
use egui::{Context, Pos2, pos2};
use ferrite_core::os_drag::{self, Pointer};

use super::FerriteApp;
use crate::explorer::view::{self, DropZone};
use crate::file_ops::Request;

/// Drags that cross the window's edge.
#[derive(Default)]
pub(super) struct OsDrag {
    /// Our own files are being dragged by the system; says when it ends.
    out: Option<Receiver<Result<(), String>>>,
}

/// Where files from the system are dropped.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Place {
    /// At this point of the window.
    At(Pos2),
    /// The system doesn't say: the current folder takes them.
    Unknown,
}

/// Whether a drop copies. Between apps that is the default and Shift moves;
/// our own files coming back move unless Ctrl is held, as within the window.
fn copies(own: bool, ctrl: bool, shift: bool) -> bool {
    if own { ctrl } else { ctrl || !shift }
}

impl FerriteApp {
    /// Follows drags to and from other apps. Call after drawing the panes.
    pub(super) fn os_drag_ui(&mut self, ctx: &Context) {
        self.drag_in(ctx, os_drag::pointer());
        self.drag_out(ctx);
    }

    fn drag_in(&mut self, ctx: &Context, pointer: Option<Pointer>) {
        let (hovered, dropped) = ctx.input(|i| {
            let hovered: Vec<PathBuf> = i
                .raw
                .hovered_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect();
            let dropped: Vec<PathBuf> = i
                .raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect();
            (hovered, dropped)
        });
        if hovered.is_empty() && dropped.is_empty() {
            return;
        }
        let place = pointer.map_or(Place::Unknown, |p| {
            Place::At(pos2(p.x as f32, p.y as f32) / ctx.pixels_per_point())
        });
        let (ctrl, shift) = pointer.map_or_else(
            || ctx.input(|i| (i.modifiers.command, i.modifiers.shift)),
            |p| (p.ctrl, p.shift),
        );
        let copy = copies(self.os_drag.out.is_some(), ctrl, shift);
        let target = self.os_drop_target(place);
        if dropped.is_empty() {
            if let Place::At(at) = place {
                view::paint_drag(ctx, at, &hovered, target.as_ref(), copy);
            }
            // The system sends nothing while the pointer moves.
            ctx.request_repaint();
            return;
        }
        match target {
            Some(zone) => self.file_ops.request(Request::Transfer {
                sources: dropped,
                dest: zone.dir,
                copy,
            }),
            None => self.toasts.info("Drop files on a folder"),
        }
        ctx.request_repaint();
    }

    /// The folder that takes files dropped at `place`.
    fn os_drop_target(&self, place: Place) -> Option<DropZone> {
        if self.popup_open() || self.rename.is_some() || self.inline_rename.is_some() {
            return None;
        }
        // The timeline and the disk map cover the panes.
        let covered = self.timeline_active || self.disk_map_active;
        match place {
            Place::At(at) => {
                let zones: Vec<DropZone> = self
                    .zones
                    .iter()
                    .filter(|_| !covered)
                    .flat_map(|(_, zones)| zones)
                    .chain(&self.sidebar_zones)
                    .cloned()
                    .collect();
                view::drop_target(&zones, at).cloned()
            }
            Place::Unknown if covered => None,
            Place::Unknown => Some(DropZone {
                rect: egui::Rect::NOTHING,
                dir: self.explorer.current.dir.clone()?,
                row: false,
            }),
        }
    }

    /// Hands a drag that left the window to the system.
    fn drag_out(&mut self, ctx: &Context) {
        if let Some(result) = self.os_drag.out.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.os_drag.out = None;
            if let Err(err) = result {
                self.toasts.error(format!("Could not drag: {err}"));
            }
            // The system's drag loop took the button's release.
            if ctx.input(|i| i.pointer.any_down()) {
                os_drag::release_button();
            }
        }
        if !os_drag::SUPPORTED || self.os_drag.out.is_some() {
            return;
        }
        let dragging = std::iter::once(&self.explorer)
            .chain(self.panes.values())
            .any(|ex| ex.drag.is_some());
        if !dragging {
            return;
        }
        // Outside the window egui no longer knows where the pointer is.
        ctx.request_repaint();
        if os_drag::pointer().is_some_and(|p| !p.over_window) {
            self.start_drag_out();
        }
    }

    fn start_drag_out(&mut self) {
        let Some(paths) = self.take_drag_out() else {
            return;
        };
        let (tx, rx) = crossbeam_channel::bounded(1);
        let waker = self.workers.waker();
        let started = os_drag::start(paths, move |result| {
            let _ = tx.send(result);
            waker();
        });
        match started {
            Ok(()) => self.os_drag.out = Some(rx),
            Err(err) => self.toasts.error(format!("Could not drag: {err}")),
        }
    }

    /// Ends the drag inside the window and returns its files, if other apps
    /// can have them. Files on a server stay in the drag: they have no path
    /// another app could open.
    fn take_drag_out(&mut self) -> Option<Vec<PathBuf>> {
        let ex = std::iter::once(&mut self.explorer)
            .chain(self.panes.values_mut())
            .find(|ex| ex.drag.is_some())?;
        let local = ex
            .drag
            .as_ref()
            .is_some_and(|d| d.paths.iter().all(|p| !ferrite_core::remote::is_remote(p)));
        if !local {
            return None;
        }
        ex.drag.take().map(|d| d.paths)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::Action;
    use crate::explorer::Drag;
    use crate::theme;
    use crate::workers::Workers;
    use egui::{Rect, vec2};
    use std::fs;

    struct Fixture {
        app: FerriteApp,
        ctx: Context,
        /// Holds `home` (shown), `other` and the test trash.
        tmp: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            fs::create_dir_all(tmp.path().join("home/alpha")).unwrap();
            fs::create_dir(tmp.path().join("other")).unwrap();
            fs::write(tmp.path().join("other/new.txt"), "new").unwrap();
            let workers = Workers::new(|| {}).with_trash(ferrite_core::ops::FolderTrash {
                dir: tmp.path().join("trash"),
            });
            let mut app = FerriteApp::with_workers(workers, tmp.path().join("home"), None);
            app.settle();
            let ctx = Context::default();
            theme::apply(&ctx);
            let mut this = Self { app, ctx, tmp };
            this.frame(vec![], vec![], None);
            this
        }

        /// Draws a frame, then follows the drag with a made-up pointer.
        fn frame(&mut self, hovered: Vec<PathBuf>, dropped: Vec<PathBuf>, at: Option<Pointer>) {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1240.0, 740.0))),
                hovered_files: hovered
                    .into_iter()
                    .map(|p| egui::HoveredFile {
                        path: Some(p),
                        ..Default::default()
                    })
                    .collect(),
                dropped_files: dropped
                    .into_iter()
                    .map(|p| egui::DroppedFile {
                        path: Some(p),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            };
            let app = &mut self.app;
            let _ = self.ctx.run_ui(input, |ui| {
                // Files are handled below, where the test sets the pointer.
                let ctx = ui.ctx().clone();
                let files = ctx.input_mut(|i| {
                    (
                        std::mem::take(&mut i.raw.hovered_files),
                        std::mem::take(&mut i.raw.dropped_files),
                    )
                });
                app.ui(ui);
                ctx.input_mut(|i| (i.raw.hovered_files, i.raw.dropped_files) = files);
                app.drag_in(&ctx, at);
            });
        }

        fn dropped_file(&self) -> PathBuf {
            self.tmp.path().join("other/new.txt")
        }

        /// The pointer over the row of `home/alpha`.
        fn over_alpha(&self) -> Pointer {
            let alpha = self.tmp.path().join("home/alpha");
            let zone = self
                .app
                .zones
                .iter()
                .flat_map(|(_, z)| z)
                .find(|z| z.row && z.dir == alpha)
                .unwrap();
            pointer(zone.rect.center())
        }
    }

    fn pointer(at: Pos2) -> Pointer {
        Pointer {
            x: at.x as i32,
            y: at.y as i32,
            over_window: true,
            ctrl: false,
            shift: false,
        }
    }

    #[test]
    fn keys_choose_between_copy_and_move() {
        assert!(copies(false, false, false), "from other apps: copy");
        assert!(!copies(false, false, true), "Shift moves");
        assert!(copies(false, true, false));
        assert!(!copies(true, false, false), "our own files move");
        assert!(copies(true, true, false));
    }

    #[test]
    fn files_from_other_apps_are_copied_into_the_folder_under_the_pointer() {
        let mut f = Fixture::new();
        let (file, at) = (f.dropped_file(), f.over_alpha());
        f.frame(vec![file.clone()], vec![], Some(at));
        assert!(!f.app.file_ops.is_busy(), "hovering changes nothing");
        f.frame(vec![], vec![file.clone()], Some(at));
        f.app.settle();
        let copied = f.tmp.path().join("home/alpha/new.txt");
        assert_eq!(fs::read_to_string(&copied).unwrap(), "new");
        assert!(file.exists());

        f.app.dispatch(Action::Undo);
        f.app.settle();
        assert!(!copied.exists() && file.exists());
    }

    #[test]
    fn shift_moves_dropped_files_and_undo_brings_them_back() {
        let mut f = Fixture::new();
        let file = f.dropped_file();
        let at = Pointer {
            shift: true,
            ..f.over_alpha()
        };
        f.frame(vec![], vec![file.clone()], Some(at));
        f.app.settle();
        let moved = f.tmp.path().join("home/alpha/new.txt");
        assert!(moved.exists() && !file.exists());
        f.app.dispatch(Action::Undo);
        f.app.settle();
        assert!(!moved.exists() && file.exists());
    }

    #[test]
    fn without_a_position_the_current_folder_takes_the_files() {
        let mut f = Fixture::new();
        let file = f.dropped_file();
        f.frame(vec![], vec![file], None);
        f.app.settle();
        assert!(f.tmp.path().join("home/new.txt").exists());
    }

    #[test]
    fn files_dropped_outside_a_folder_or_on_a_popup_go_nowhere() {
        let mut f = Fixture::new();
        let (file, alpha) = (f.dropped_file(), f.over_alpha());
        // The title bar.
        f.frame(vec![], vec![file.clone()], Some(pointer(pos2(600.0, 5.0))));
        assert!(!f.app.file_ops.is_busy());
        assert_eq!(f.app.toasts.last(), Some("Drop files on a folder"));
        f.app.dispatch(Action::CommandPalette);
        f.frame(vec![], vec![file], Some(alpha));
        assert!(!f.app.file_ops.is_busy());
    }

    #[test]
    fn a_drag_that_leaves_the_window_takes_its_files_along() {
        let mut f = Fixture::new();
        assert_eq!(f.app.take_drag_out(), None);
        let paths = vec![f.tmp.path().join("home/alpha")];
        f.app.explorer.drag = Some(Drag {
            paths: paths.clone(),
            hover_dir: None,
        });
        assert_eq!(f.app.take_drag_out(), Some(paths));
        assert!(f.app.explorer.drag.is_none(), "the inner drag is over");

        let server = vec![PathBuf::from("sftp://host/file.txt")];
        f.app.explorer.drag = Some(Drag {
            paths: server,
            hover_dir: None,
        });
        assert_eq!(f.app.take_drag_out(), None);
        assert!(f.app.explorer.drag.is_some());
    }
}
