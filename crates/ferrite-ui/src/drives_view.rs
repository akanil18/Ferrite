//! The Drives popup: every mounted drive with a used/free bar. Read on a
//! thread when opened and every few seconds while open, so drives that are
//! plugged in or removed show up.

use std::path::PathBuf;
use std::time::Duration;

use crossbeam_channel::Receiver;
use egui::{Align2, Context, Id, Key, Modifiers, Rect, Sense, pos2, vec2};
use ferrite_core::drives::{self, Drive, Kind};
use ferrite_core::format::format_size;

use crate::{finder, popup, theme};

const ROW_HEIGHT: f32 = 58.0;
/// Seconds between re-reads while open.
const REFRESH: f64 = 3.0;

pub enum Outcome {
    Open,
    Close,
    /// Browse this drive.
    Browse(PathBuf),
    /// Open this drive's disk map; `admin` reads its file table as
    /// administrator.
    Analyze {
        root: PathBuf,
        admin: bool,
    },
    /// Eject this drive.
    Eject(PathBuf),
    /// The Windows Properties dialog of this drive (file system,
    /// capacity, BitLocker).
    Properties(PathBuf),
    /// The Windows Format dialog for this drive.
    Format(PathBuf),
}

#[derive(Default)]
pub struct DrivesView {
    pub drives: Vec<Drive>,
    pub loaded: bool,
    /// Opened to pick a drive to analyze: Enter opens its disk map.
    pub analyze: bool,
    selected: usize,
    opened_at: Option<f64>,
    read_at: f64,
    rx: Option<Receiver<Vec<Drive>>>,
}

impl DrivesView {
    /// The popup for picking a drive to scan.
    pub fn analyzing() -> Self {
        Self {
            analyze: true,
            ..Self::default()
        }
    }

    /// Starts reading the drives (unless a read is running).
    pub fn refresh(&mut self, now: f64) {
        if self.rx.is_some() {
            return;
        }
        self.read_at = now;
        let (tx, rx) = crossbeam_channel::bounded(1);
        let spawned = std::thread::Builder::new()
            .name("ferrite-drives".into())
            .spawn(move || {
                let _ = tx.send(drives::list());
            });
        if spawned.is_ok() {
            self.rx = Some(rx);
        }
    }

    /// Takes a finished read; true when the list changed.
    pub fn pump(&mut self) -> bool {
        let Some(found) = self.rx.as_ref().and_then(|rx| rx.try_recv().ok()) else {
            return false;
        };
        self.rx = None;
        self.loaded = true;
        let keep = self.drives.get(self.selected).map(|d| d.root.clone());
        self.drives = found;
        self.selected = keep
            .and_then(|k| self.drives.iter().position(|d| d.root == k))
            .unwrap_or(0);
        true
    }

    pub fn selected(&self) -> Option<&Drive> {
        self.drives.get(self.selected)
    }

    /// What Enter does with a drive (`admin`: with Shift).
    fn open(&self, drive: &Drive, admin: bool) -> Outcome {
        if self.analyze {
            analyze(drive, admin)
        } else {
            Outcome::Browse(drive.root.clone())
        }
    }

    pub fn ui(&mut self, ctx: &Context, screen: Rect) -> Outcome {
        let now = ctx.input(|i| i.time);
        let opened_at = *self.opened_at.get_or_insert(now);
        if !self.loaded && self.rx.is_none() || now - self.read_at > REFRESH {
            self.refresh(now);
        }
        self.pump();
        ctx.request_repaint_after(Duration::from_millis(500));
        let n = self.drives.len();
        let windows = ferrite_core::eject::SUPPORTED;
        let (esc, admin, enter, analyze_key, eject, props, format, delta) = ctx.input_mut(|i| {
            let mut delta = 0isize;
            for (key, d) in [
                (Key::ArrowDown, 1),
                (Key::J, 1),
                (Key::ArrowUp, -1),
                (Key::K, -1),
            ] {
                if i.consume_key(Modifiers::NONE, key) {
                    delta += d;
                }
            }
            (
                i.consume_key(Modifiers::NONE, Key::Escape),
                // Shift would also match the plain keys below.
                i.modifiers.shift,
                i.consume_key(Modifiers::NONE, Key::Enter) | i.consume_key(Modifiers::NONE, Key::L),
                i.consume_key(Modifiers::NONE, Key::A),
                windows && i.consume_key(Modifiers::NONE, Key::E),
                windows && i.consume_key(Modifiers::NONE, Key::P),
                windows && i.consume_key(Modifiers::NONE, Key::F),
                delta,
            )
        });
        if esc {
            return Outcome::Close;
        }
        if n > 0 {
            self.selected = (self.selected as isize + delta).clamp(0, n as isize - 1) as usize;
        }
        let mut chosen = None;
        let width = (theme::PALETTE_WIDTH * 1.1).min(screen.width() - 40.0);
        let top = pos2(screen.center().x, screen.top() + screen.height() * 0.14);
        popup::show(
            ctx,
            Id::new("ferrite_drives"),
            top,
            width,
            opened_at,
            |ui| {
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new(if self.analyze {
                        "  Analyze which drive?"
                    } else {
                        "  Drives"
                    })
                    .font(theme::ui_bold_font(theme::TITLE_FONT_SIZE))
                    .color(theme::text()),
                );
                finder::divider(ui);
                ui.add_space(4.0);
                if self.drives.is_empty() {
                    let text = if self.loaded {
                        "No drives found"
                    } else {
                        "Reading drives…"
                    };
                    ui.label(
                        egui::RichText::new(format!("  {text}"))
                            .font(theme::ui_font(theme::ROW_FONT_SIZE))
                            .color(theme::text_dim()),
                    );
                }
                for (i, drive) in self.drives.iter().enumerate() {
                    let (row, response) = ui.allocate_exact_size(
                        vec2(ui.available_width(), ROW_HEIGHT),
                        Sense::click(),
                    );
                    paint_drive(ui, row, drive, i == self.selected, response.hovered());
                    if response.clicked() {
                        self.selected = i;
                    }
                    if response.double_clicked() {
                        chosen = Some(self.open(drive, admin));
                    }
                }
                finder::divider(ui);
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(
                        if self.analyze && self.selected().is_some_and(has_file_table) {
                            "Enter scans the whole drive · Shift+Enter fast, as administrator · Esc"
                        } else if self.analyze {
                            "Enter scans the whole drive · Esc closes"
                        } else if ferrite_core::eject::SUPPORTED {
                            "Enter opens · A disk map · E eject · P properties · F format · Esc"
                        } else {
                            "Enter opens · A disk map · Esc closes"
                        },
                    )
                    .font(theme::mono_font(theme::STATUS_FONT_SIZE))
                    .color(theme::text_dim()),
                );
                ui.add_space(4.0);
            },
        );
        if let Some(outcome) = chosen {
            return outcome;
        }
        match (self.selected(), enter, analyze_key, eject) {
            (Some(d), true, _, _) => self.open(d, admin),
            (Some(d), _, true, _) => analyze(d, admin),
            (Some(d), _, _, true) => Outcome::Eject(d.root.clone()),
            (Some(d), ..) if props => Outcome::Properties(d.root.clone()),
            (Some(d), ..) if format => Outcome::Format(d.root.clone()),
            _ => Outcome::Open,
        }
    }
}

/// Whether the drive can be scanned from its file table.
fn has_file_table(drive: &Drive) -> bool {
    ferrite_index::admin_scan::SUPPORTED && drive.fs == "NTFS" && drive.kind != Kind::Network
}

fn analyze(drive: &Drive, admin: bool) -> Outcome {
    Outcome::Analyze {
        root: drive.root.clone(),
        admin: admin && has_file_table(drive),
    }
}

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Fixed => "",
        Kind::Removable => " · removable",
        Kind::Network => " · network",
        Kind::Optical => " · optical",
    }
}

fn paint_drive(ui: &egui::Ui, row: Rect, d: &Drive, selected: bool, hovered: bool) {
    let painter = ui.painter();
    let pill = row.shrink2(vec2(0.0, 2.0));
    if selected {
        painter.rect_filled(pill, theme::ROW_RADIUS, theme::selection());
    } else if hovered {
        painter.rect_filled(pill, theme::ROW_RADIUS, theme::hover_fill());
    }
    let left = row.left() + 14.0;
    finder::icon(painter, left, row.top() + 20.0, true);
    let text_left = left + theme::ROW_ICON_SIZE + 12.0;
    painter.text(
        pos2(text_left, row.top() + 20.0),
        Align2::LEFT_CENTER,
        d.title(),
        theme::ui_font(theme::ROW_FONT_SIZE),
        theme::text(),
    );
    painter.text(
        pos2(row.right() - 14.0, row.top() + 20.0),
        Align2::RIGHT_CENTER,
        format!(
            "{} free of {}{}{}",
            format_size(d.free),
            format_size(d.total),
            if d.fs.is_empty() {
                String::new()
            } else {
                format!(" · {}", d.fs)
            },
            kind_name(d.kind)
        ),
        theme::mono_font(theme::STATUS_FONT_SIZE - 1.0),
        theme::text_dim(),
    );
    let track = Rect::from_min_max(
        pos2(text_left, row.bottom() - 18.0),
        pos2(row.right() - 14.0, row.bottom() - 10.0),
    );
    painter.rect_filled(track, 4.0, theme::drive_track());
    let fill = d.fill();
    let used = Rect::from_min_size(track.min, vec2(track.width() * fill, track.height()));
    let color = if selected && fill <= 0.9 {
        theme::text()
    } else {
        theme::drive_fill(fill)
    };
    painter.rect_filled(used, 4.0, color);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_drives_on_a_thread() {
        let mut view = DrivesView::default();
        view.refresh(0.0);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !view.pump() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(view.loaded);
        assert!(view.selected().is_some(), "at least the system drive");
    }
}
