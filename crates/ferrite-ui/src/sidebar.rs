//! The navigation sidebar (Ctrl+B): pinned folders, the usual home folders,
//! drives with usage bars and the Recycle Bin. Drives are read on a thread
//! (through [`DrivesView`]) every few seconds while the sidebar is shown.
//! Entries are drop targets: dragging rows onto one moves or copies there.

use std::path::{Path, PathBuf};
use std::time::Duration;

use egui::{Align2, Rect, ScrollArea, Sense, Ui, UiBuilder, pos2, vec2};
use ferrite_core::drives::Drive;

use crate::drives_view::DrivesView;
use crate::explorer::view::DropZone;
use crate::i18n::tr;
use crate::{finder, theme};

/// Seconds between drive re-reads.
const REFRESH: f64 = 3.0;
const HEADER_HEIGHT: f32 = 30.0;

pub enum Outcome {
    None,
    Open(PathBuf),
    Unpin(PathBuf),
    /// The eject button of this drive.
    Eject(PathBuf),
    RecycleBin,
}

/// What one row points at.
struct Place<'a> {
    title: String,
    path: Option<&'a Path>,
    /// Used share for drives.
    fill: Option<f32>,
    /// Draw an eject button (removable drives).
    eject: bool,
}

#[derive(Default)]
pub struct Sidebar {
    drives: DrivesView,
    read_at: Option<f64>,
}

/// What the sidebar shows, borrowed from the app.
pub struct Places<'a> {
    pub pinned: &'a [PathBuf],
    pub special: &'a [(&'static str, PathBuf)],
    pub home: Option<&'a Path>,
    pub current: Option<&'a Path>,
    pub bin: bool,
}

impl Sidebar {
    /// Draws the sidebar in `rect`. Returns what was clicked and the drop
    /// zones of its folder rows.
    pub fn show(&mut self, ui: &mut Ui, rect: Rect, places: &Places) -> (Outcome, Vec<DropZone>) {
        self.poll_drives(ui.ctx());
        ui.painter().rect_filled(rect, 0.0, theme::bar());
        ui.painter()
            .vline(rect.right() - 0.5, rect.y_range(), theme::divider());
        let current = best_match(places, &self.drives.drives);
        let mut outcome = Outcome::None;
        let mut zones = Vec::new();
        let mut child = ui.new_child(UiBuilder::new().max_rect(rect.shrink2(vec2(8.0, 6.0))));
        child.set_clip_rect(rect.intersect(ui.clip_rect()));
        ScrollArea::vertical()
            .id_salt("ferrite_sidebar")
            .auto_shrink(false)
            .show(&mut child, |ui| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                let mut row = |ui: &mut Ui, place: Place, pinned: bool| {
                    let hit = place.path.is_some() && place.path == current;
                    let (r, clicked, secondary, eject) = place_row(ui, &place, hit);
                    if let (true, Some(path)) = (eject, place.path) {
                        outcome = Outcome::Eject(path.to_path_buf());
                    } else if let Some(path) = place.path {
                        zones.push(DropZone {
                            rect: r,
                            dir: path.to_path_buf(),
                            row: true,
                        });
                        if clicked {
                            outcome = Outcome::Open(path.to_path_buf());
                        } else if secondary && pinned {
                            outcome = Outcome::Unpin(path.to_path_buf());
                        }
                    } else if clicked {
                        outcome = Outcome::RecycleBin;
                    }
                };
                if !places.pinned.is_empty() {
                    header(ui, tr("sidebar.pinned", "Pinned"));
                    for path in places.pinned {
                        row(ui, folder_place(path, None), true);
                    }
                }
                header(ui, tr("sidebar.places", "Places"));
                if let Some(home) = places.home {
                    row(
                        ui,
                        folder_place(home, Some(tr("sidebar.home", "Home"))),
                        false,
                    );
                }
                for (title, path) in places.special {
                    row(ui, folder_place(path, Some(title)), false);
                }
                header(ui, tr("sidebar.this_pc", "This PC"));
                if self.drives.drives.is_empty() && !self.drives.loaded {
                    header(ui, tr("sidebar.reading_drives", "Reading drives…"));
                }
                for drive in &self.drives.drives {
                    let place = Place {
                        title: drive.title(),
                        path: Some(&drive.root),
                        fill: Some(drive.fill()),
                        eject: ferrite_core::eject::SUPPORTED
                            && drive.kind == ferrite_core::drives::Kind::Removable,
                    };
                    row(ui, place, false);
                }
                if places.bin {
                    ui.add_space(6.0);
                    let place = Place {
                        title: tr("sidebar.recycle_bin", "Recycle Bin").into(),
                        path: None,
                        fill: None,
                        eject: false,
                    };
                    row(ui, place, false);
                }
            });
        (outcome, zones)
    }

    /// Starts a drive read when due and takes a finished one.
    fn poll_drives(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        if self.read_at.is_none_or(|at| now - at > REFRESH) {
            self.read_at = Some(now);
            self.drives.refresh(now);
        }
        self.drives.pump();
        ctx.request_repaint_after(Duration::from_secs_f64(REFRESH));
    }
}

fn folder_place<'a>(path: &'a Path, title: Option<&str>) -> Place<'a> {
    let title = title.map(str::to_owned).unwrap_or_else(|| {
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string())
    });
    Place {
        title,
        path: Some(path),
        fill: None,
        eject: false,
    }
}

/// The entry the current folder is in: the deepest one that contains it.
fn best_match<'a>(places: &'a Places, drives: &'a [Drive]) -> Option<&'a Path> {
    let current = places.current?;
    let pinned = places.pinned.iter().map(PathBuf::as_path);
    let special = places.special.iter().map(|(_, p)| p.as_path());
    let drives = drives.iter().map(|d| d.root.as_path());
    pinned
        .chain(places.home)
        .chain(special)
        .chain(drives)
        .filter(|p| current.starts_with(p))
        .max_by_key(|p| p.components().count())
}

fn header(ui: &mut Ui, text: &str) {
    let (rect, _) =
        ui.allocate_exact_size(vec2(ui.available_width(), HEADER_HEIGHT), Sense::hover());
    ui.painter().text(
        pos2(rect.left() + 10.0, rect.bottom() - 9.0),
        Align2::LEFT_BOTTOM,
        text.to_uppercase(),
        theme::mono_font(theme::BADGE_FONT_SIZE),
        theme::text_dim(),
    );
}

/// One row. Returns its rect, whether it was clicked, right-clicked, and
/// whether its eject button was clicked.
fn place_row(ui: &mut Ui, place: &Place, current: bool) -> (Rect, bool, bool, bool) {
    let height = if place.fill.is_some() {
        theme::SIDEBAR_ROW_HEIGHT + 8.0
    } else {
        theme::SIDEBAR_ROW_HEIGHT
    };
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
    let painter = ui.painter();
    if current {
        painter.rect_filled(
            rect,
            theme::ROW_RADIUS,
            theme::with_opacity(theme::ember(), theme::ACTIVE_TAB_OPACITY),
        );
    } else if response.hovered() {
        painter.rect_filled(rect, theme::ROW_RADIUS, theme::hover_fill());
    }
    let cy = rect.top() + theme::SIDEBAR_ROW_HEIGHT / 2.0;
    let left = rect.left() + 10.0;
    match place.path {
        Some(_) => finder::icon(painter, left, cy, true),
        None => {
            let r = Rect::from_center_size(
                pos2(left + theme::ROW_ICON_SIZE / 2.0, cy),
                vec2(theme::ROW_ICON_SIZE, theme::ROW_ICON_SIZE),
            );
            crate::explorer::view::paint_file(painter, r, theme::text_dim());
        }
    }
    let text_left = left + theme::ROW_ICON_SIZE + 10.0;
    let color = if current {
        theme::ember()
    } else {
        theme::text()
    };
    let button = place
        .eject
        .then(|| Rect::from_center_size(pos2(rect.right() - 16.0, cy), vec2(24.0, 24.0)));
    let max = button.map_or(rect.right(), |b| b.left()) - text_left - 6.0;
    let mut job = egui::text::LayoutJob::simple_singleline(
        place.title.clone(),
        theme::ui_font(theme::SIDEBAR_FONT_SIZE),
        color,
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width(max);
    let galley = painter.layout_job(job);
    painter.galley(pos2(text_left, cy - galley.size().y / 2.0), galley, color);
    if let Some(fill) = place.fill {
        let track = Rect::from_min_size(
            pos2(text_left, rect.bottom() - 9.0),
            vec2(rect.right() - text_left - 10.0, 4.0),
        );
        painter.rect_filled(track, 2.0, theme::with_opacity(theme::text(), 0.08));
        let bar = Rect::from_min_size(track.min, vec2(track.width() * fill.clamp(0.0, 1.0), 4.0));
        painter.rect_filled(bar, 2.0, theme::ember());
    }
    let ejected = button.is_some_and(|b| eject_button(ui, b));
    let response = match place.path {
        Some(path) => response.on_hover_text(path.display().to_string()),
        None => response,
    };
    (
        rect,
        response.clicked() && !ejected,
        response.secondary_clicked(),
        ejected,
    )
}

/// A small eject symbol (triangle over a bar). True when clicked.
fn eject_button(ui: &Ui, rect: Rect) -> bool {
    let response = ui
        .interact(
            rect,
            ui.id().with(("eject", rect.min.y as i32)),
            Sense::click(),
        )
        .on_hover_text("Eject");
    let painter = ui.painter();
    if response.hovered() {
        painter.rect_filled(rect, theme::ROW_RADIUS, theme::hover_fill());
    }
    let color = if response.hovered() {
        theme::ember()
    } else {
        theme::text_dim()
    };
    let c = rect.center();
    painter.add(egui::Shape::convex_polygon(
        vec![
            pos2(c.x, c.y - 6.0),
            pos2(c.x + 6.0, c.y + 1.0),
            pos2(c.x - 6.0, c.y + 1.0),
        ],
        color,
        egui::Stroke::NONE,
    ));
    painter.rect_filled(
        Rect::from_min_max(pos2(c.x - 6.0, c.y + 3.5), pos2(c.x + 6.0, c.y + 5.5)),
        0.0,
        color,
    );
    response.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_deepest_place_holding_the_current_folder_wins() {
        let home = PathBuf::from("/home/me");
        let special = vec![("Documents", home.join("Documents"))];
        let pinned = vec![home.join("Documents/work")];
        let current = home.join("Documents/work/src");
        let places = Places {
            pinned: &pinned,
            special: &special,
            home: Some(&home),
            current: Some(&current),
            bin: false,
        };
        assert_eq!(best_match(&places, &[]), Some(pinned[0].as_path()));
        let elsewhere = PathBuf::from("/tmp");
        let places = Places {
            current: Some(&elsewhere),
            ..places
        };
        assert_eq!(best_match(&places, &[]), None);
    }
}
