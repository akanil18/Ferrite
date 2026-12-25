//! The Properties popup (Alt+Enter): type, location, sizes (also on disk),
//! what a folder holds (counted on a thread), dates, the app that opens
//! the file, image size, and the read-only and hidden attributes, which
//! can be changed (as an undoable operation).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crossbeam_channel::Receiver;
use egui::{Align2, Context, Id, Key, Modifiers, Rect, Sense, pos2, vec2};
use ferrite_core::format::{format_count, format_size, group_thousands};
use ferrite_core::jobs::CancelToken;
use ferrite_core::ops::Op;
use ferrite_core::properties::{self, Contents, HIDDEN_EDITABLE, Info};

use crate::{finder, popup, theme};

const LABEL_WIDTH: f32 = 130.0;
const LINE_HEIGHT: f32 = 26.0;

pub enum Outcome {
    Open,
    Close,
    /// Change attributes: run these ops (undoable).
    Run(Vec<Op>),
    /// Open the system's own Properties dialog for this path.
    SystemDialog(PathBuf),
}

enum Msg {
    Read {
        infos: Vec<Info>,
        image: Option<(u32, u32, String)>,
        errors: usize,
    },
    Contents(Contents, bool),
}

pub struct PropertiesView {
    targets: Vec<PathBuf>,
    infos: Vec<Info>,
    image: Option<(u32, u32, String)>,
    errors: usize,
    contents: Option<Contents>,
    counting: bool,
    loaded: bool,
    rx: Receiver<Msg>,
    cancel: CancelToken,
    opened_at: Option<f64>,
}

impl Drop for PropertiesView {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl PropertiesView {
    /// Starts reading `targets` on a thread; `waker` repaints as results
    /// come in.
    pub fn new(targets: Vec<PathBuf>, waker: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (tx, rx) = crossbeam_channel::unbounded();
        let cancel = CancelToken::new();
        let token = cancel.clone();
        let paths = targets.clone();
        let spawned = std::thread::Builder::new()
            .name("ferrite-properties".into())
            .spawn(move || {
                let mut infos = Vec::new();
                let mut errors = 0;
                for path in &paths {
                    match properties::read(path) {
                        Ok(info) => infos.push(info),
                        Err(_) => errors += 1,
                    }
                }
                let image = match &infos[..] {
                    [one] if !one.is_dir => ferrite_preview::image::dimensions(&one.path),
                    _ => None,
                };
                let folders = infos.iter().any(|i| i.is_dir);
                let _ = tx.send(Msg::Read {
                    infos,
                    image,
                    errors,
                });
                waker();
                if !folders && paths.len() < 2 {
                    return;
                }
                let mut last = std::time::Instant::now();
                let done = properties::measure(&paths, &token, |c| {
                    if last.elapsed() > Duration::from_millis(100) {
                        last = std::time::Instant::now();
                        let _ = tx.send(Msg::Contents(*c, false));
                        waker();
                    }
                });
                if let Some(c) = done {
                    let _ = tx.send(Msg::Contents(c, true));
                    waker();
                }
            });
        if let Err(err) = spawned {
            log::warn!("could not read properties: {err}");
        }
        Self {
            counting: true,
            targets,
            infos: Vec::new(),
            image: None,
            errors: 0,
            contents: None,
            loaded: false,
            rx,
            cancel,
            opened_at: None,
        }
    }

    fn pump(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Read {
                    infos,
                    image,
                    errors,
                } => {
                    self.counting = infos.iter().any(|i| i.is_dir) || infos.len() > 1;
                    self.infos = infos;
                    self.image = image;
                    self.errors = errors;
                    self.loaded = true;
                }
                Msg::Contents(c, done) => {
                    self.contents = Some(c);
                    self.counting = !done;
                }
            }
        }
    }

    /// Ops that flip read-only (`readonly`) or hidden on every target,
    /// all set to the same new value.
    fn toggle(&mut self, readonly: bool) -> Option<Vec<Op>> {
        let first = self.infos.first()?.attrs;
        let value = if readonly {
            !first.readonly
        } else {
            !first.hidden
        };
        let ops = self
            .infos
            .iter_mut()
            .map(|info| {
                let from = (info.attrs.readonly, info.attrs.hidden);
                if readonly {
                    info.attrs.readonly = value;
                } else {
                    info.attrs.hidden = value;
                }
                Op::SetAttributes {
                    path: info.path.clone(),
                    to: (info.attrs.readonly, info.attrs.hidden),
                    from,
                }
            })
            .filter(|op| matches!(op, Op::SetAttributes { to, from, .. } if to != from))
            .collect::<Vec<_>>();
        (!ops.is_empty()).then_some(ops)
    }

    pub fn ui(&mut self, ctx: &Context, screen: Rect) -> Outcome {
        let now = ctx.input(|i| i.time);
        let opened_at = *self.opened_at.get_or_insert(now);
        self.pump();
        let (esc, readonly, hidden, system) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::Escape)
                    || i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::R),
                i.consume_key(Modifiers::NONE, Key::H),
                i.consume_key(Modifiers::NONE, Key::W),
            )
        });
        if esc {
            return Outcome::Close;
        }
        if system
            && cfg!(windows)
            && let Some(path) = self.targets.first()
        {
            return Outcome::SystemDialog(path.clone());
        }
        let mut clicked = None;
        let width = (theme::PALETTE_WIDTH * 1.05).min(screen.width() - 40.0);
        let top = pos2(screen.center().x, screen.top() + screen.height() * 0.12);
        popup::show(
            ctx,
            Id::new("ferrite_properties"),
            top,
            width,
            opened_at,
            |ui| {
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new(format!("  {}", self.title()))
                        .font(theme::ui_bold_font(theme::TITLE_FONT_SIZE))
                        .color(theme::text()),
                );
                finder::divider(ui);
                ui.add_space(4.0);
                for (label, value) in self.lines() {
                    line(ui, label, &value);
                }
                if let Some(attrs) = self.infos.first().map(|i| i.attrs) {
                    finder::divider(ui);
                    if let Some(which) = attr_toggles(ui, attrs, self.infos.len() > 1) {
                        clicked = Some(which);
                    }
                }
                finder::divider(ui);
                ui.add_space(6.0);
                let hint = if cfg!(windows) {
                    "R read-only · H hidden · W Windows Properties · Esc closes"
                } else {
                    "R read-only · Esc closes"
                };
                ui.label(
                    egui::RichText::new(hint)
                        .font(theme::mono_font(theme::STATUS_FONT_SIZE))
                        .color(theme::text_dim()),
                );
                ui.add_space(4.0);
            },
        );
        let flip = match clicked {
            Some(readonly) => Some(readonly),
            None if readonly => Some(true),
            None if hidden && HIDDEN_EDITABLE => Some(false),
            None => None,
        };
        if let Some(readonly) = flip
            && let Some(ops) = self.toggle(readonly)
        {
            return Outcome::Run(ops);
        }
        if self.counting {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        Outcome::Open
    }

    fn title(&self) -> String {
        match &self.targets[..] {
            [one] => name_of(one),
            many => format!("{} items", group_thousands(many.len())),
        }
    }

    /// Label and value of each line, in order.
    fn lines(&self) -> Vec<(&'static str, String)> {
        if !self.loaded {
            return vec![("", "Reading…".to_owned())];
        }
        let mut out = Vec::new();
        let counted = |c: &Contents| {
            format!(
                "{}, {}",
                format_count(c.files as usize, "file", "files"),
                format_count(c.folders as usize, "folder", "folders")
            )
        };
        let more = if self.counting { " (counting…)" } else { "" };
        match &self.infos[..] {
            [info] => {
                out.push(("Type", kind_of(info)));
                if let Some(app) = &info.opens_with {
                    out.push(("Opens with", app.clone()));
                }
                if let Some(parent) = info.path.parent() {
                    out.push(("Location", parent.display().to_string()));
                }
                if info.is_dir {
                    if let Some(c) = &self.contents {
                        out.push(("Size", format!("{}{more}", size_and_bytes(c.bytes))));
                        out.push(("Contains", counted(c)));
                    } else {
                        out.push(("Size", "counting…".to_owned()));
                    }
                } else {
                    out.push(("Size", size_and_bytes(info.size)));
                    if let Some(disk) = info.on_disk {
                        out.push(("Size on disk", size_and_bytes(disk)));
                    }
                }
                if let Some((w, h, format)) = &self.image {
                    out.push(("Image", format!("{w} × {h} · {format}")));
                }
                for (label, time) in [
                    ("Created", info.created),
                    ("Modified", info.modified),
                    ("Accessed", info.accessed),
                ] {
                    if let Some(t) = time.and_then(secs) {
                        out.push((label, ferrite_core::time::full_time(t)));
                    }
                }
            }
            infos => {
                let folders = infos.iter().filter(|i| i.is_dir).count();
                out.push((
                    "Selected",
                    format!(
                        "{}, {}",
                        format_count(infos.len() - folders, "file", "files"),
                        format_count(folders, "folder", "folders")
                    ),
                ));
                if let Some(parent) = infos.first().and_then(|i| i.path.parent()) {
                    out.push(("Location", parent.display().to_string()));
                }
                match &self.contents {
                    Some(c) => {
                        out.push(("Size", format!("{}{more}", size_and_bytes(c.bytes))));
                        out.push(("Contains", counted(c)));
                    }
                    None => out.push(("Size", "counting…".to_owned())),
                }
            }
        }
        if self.errors > 0 {
            out.push((
                "Unreadable",
                format_count(self.errors, "item", "items").to_string(),
            ));
        }
        out
    }
}

fn secs(t: SystemTime) -> Option<i64> {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs() as i64)
}

fn name_of(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

fn kind_of(info: &Info) -> String {
    let base = if info.is_dir {
        "Folder".to_owned()
    } else {
        match info.path.extension() {
            Some(ext) => format!("{} file", ext.to_string_lossy().to_uppercase()),
            None => "File".to_owned(),
        }
    };
    if info.is_link {
        format!("{base} (link)")
    } else {
        base
    }
}

/// `1.2 MB (1,234,567 bytes)`.
fn size_and_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format_size(bytes)
    } else {
        format!(
            "{} ({} bytes)",
            format_size(bytes),
            group_thousands(bytes as usize)
        )
    }
}

fn line(ui: &mut egui::Ui, label: &str, value: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), LINE_HEIGHT), Sense::hover());
    let painter = ui.painter();
    painter.text(
        pos2(rect.left() + 12.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        theme::ui_font(theme::ROW_FONT_SIZE - 1.5),
        theme::text_dim(),
    );
    let galley = painter.layout_no_wrap(
        value.to_owned(),
        theme::mono_font(theme::STATUS_FONT_SIZE),
        theme::text(),
    );
    let room = rect.width() - LABEL_WIDTH - 12.0;
    let clip = Rect::from_min_size(
        pos2(rect.left() + LABEL_WIDTH, rect.top()),
        vec2(room, rect.height()),
    );
    painter.with_clip_rect(clip).galley(
        pos2(
            rect.left() + LABEL_WIDTH,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        theme::text(),
    );
}

/// Read-only and hidden switches; returns `Some(true)` when read-only was
/// clicked, `Some(false)` for hidden.
fn attr_toggles(ui: &mut egui::Ui, attrs: properties::Attrs, mixed: bool) -> Option<bool> {
    let mut clicked = None;
    let (rect, _) = ui.allocate_exact_size(
        vec2(ui.available_width(), LINE_HEIGHT + 8.0),
        Sense::hover(),
    );
    ui.painter().text(
        pos2(rect.left() + 12.0, rect.center().y),
        Align2::LEFT_CENTER,
        if mixed {
            "Attributes (all)"
        } else {
            "Attributes"
        },
        theme::ui_font(theme::ROW_FONT_SIZE - 1.5),
        theme::text_dim(),
    );
    let mut x = rect.left() + LABEL_WIDTH;
    let mut chips = vec![("Read-only", attrs.readonly, Some(true))];
    chips.push(("Hidden", attrs.hidden, HIDDEN_EDITABLE.then_some(false)));
    if attrs.system {
        chips.push(("System", true, None));
    }
    if attrs.archive {
        chips.push(("Archive", true, None));
    }
    for (label, on, action) in chips {
        let galley = ui.painter().layout_no_wrap(
            label.to_owned(),
            theme::mono_font(theme::STATUS_FONT_SIZE),
            theme::text(),
        );
        let chip = Rect::from_min_size(
            pos2(x, rect.center().y - 12.0),
            vec2(galley.size().x + 20.0, 24.0),
        );
        let response = ui.interact(chip, Id::new(("ferrite_attr", label)), Sense::click());
        let fill = if on {
            theme::teal()
        } else if response.hovered() && action.is_some() {
            theme::hover_fill()
        } else {
            theme::sunk()
        };
        ui.painter().rect_filled(chip, theme::ROW_RADIUS, fill);
        let color = if on || action.is_some() {
            theme::text()
        } else {
            theme::text_dim()
        };
        ui.painter().galley(
            pos2(chip.left() + 10.0, chip.center().y - galley.size().y / 2.0),
            galley,
            color,
        );
        if response.clicked()
            && let Some(which) = action
        {
            clicked = Some(which);
        }
        x = chip.right() + 8.0;
    }
    clicked
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loaded(targets: Vec<PathBuf>) -> PropertiesView {
        let mut view = PropertiesView::new(targets, Arc::new(|| {}));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !view.loaded || view.counting {
            assert!(std::time::Instant::now() < deadline, "timed out");
            std::thread::sleep(Duration::from_millis(5));
            view.pump();
        }
        view
    }

    #[test]
    fn shows_a_file_a_folder_and_a_selection() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("docs/deep")).unwrap();
        std::fs::write(tmp.path().join("docs/deep/a.md"), [0u8; 2000]).unwrap();
        std::fs::write(tmp.path().join("notes.txt"), "hello").unwrap();

        let file = loaded(vec![tmp.path().join("notes.txt")]);
        let lines = file.lines();
        let get = |lines: &[(&str, String)], key: &str| {
            lines
                .iter()
                .find(|(l, _)| *l == key)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(get(&lines, "Type").as_deref(), Some("TXT file"));
        assert_eq!(get(&lines, "Size").as_deref(), Some("5 B"));
        assert!(get(&lines, "Modified").is_some());

        let folder = loaded(vec![tmp.path().join("docs")]);
        let lines = folder.lines();
        assert_eq!(get(&lines, "Type").as_deref(), Some("Folder"));
        assert_eq!(get(&lines, "Contains").as_deref(), Some("1 file, 1 folder"));

        let both = loaded(vec![tmp.path().join("docs"), tmp.path().join("notes.txt")]);
        let lines = both.lines();
        assert_eq!(both.title(), "2 items");
        assert_eq!(get(&lines, "Selected").as_deref(), Some("1 file, 1 folder"));
        assert!(get(&lines, "Size").unwrap().contains("(2,005 bytes)"));
    }

    #[test]
    fn toggling_read_only_makes_undoable_ops() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a"), "x").unwrap();
        std::fs::write(tmp.path().join("b"), "y").unwrap();
        let mut view = loaded(vec![tmp.path().join("a"), tmp.path().join("b")]);
        let ops = view.toggle(true).unwrap();
        assert_eq!(ops.len(), 2);
        let Op::SetAttributes { to, from, .. } = &ops[0] else {
            panic!()
        };
        assert_eq!((to.0, from.0), (true, false));
        assert_eq!(to.1, from.1, "hidden stays");
        assert!(view.infos.iter().all(|i| i.attrs.readonly));
    }
}
