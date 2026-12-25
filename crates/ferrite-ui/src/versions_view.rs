//! "Previous versions…": older versions of the selected file or folder from
//! shadow copies and File History, with what changed since then in text
//! files. Enter restores one, C puts a copy next to the current file; both
//! can be undone. Disk work runs on threads.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use crossbeam_channel::{Receiver, Sender};
use egui::{Context, Id, Key, Modifiers, Rect, RichText, ScrollArea, Sense, pos2, vec2};
use ferrite_core::format::{format_count, format_size};
use ferrite_core::jobs::CancelToken;
use ferrite_core::line_diff::{self, Line};
use ferrite_core::ops::Op;
use ferrite_core::previous_versions::{self, Source, Stores, Version};
use ferrite_core::time::full_time;
use ferrite_preview::Preview;
use ferrite_preview::text::{Limits, load_text};

use crate::finder::{self, Nav};
use crate::{popup, theme};

const CONTEXT_LINES: usize = 3;
const ROW: f32 = 30.0;

pub enum Outcome {
    Open,
    Close,
    /// Run these ops; `label` is for the toast and undo, `select` is the
    /// name to select afterwards.
    Run {
        ops: Vec<Op>,
        label: String,
        select: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Plain,
    Added,
    Removed,
}

type Changes = Vec<(Tone, String)>;

enum Msg {
    Found(Vec<Version>),
    Changes(usize, Changes),
}

pub struct VersionsView {
    path: PathBuf,
    /// `None` while looking.
    versions: Option<Vec<Version>>,
    selected: usize,
    /// Of the selected version; `None` while comparing.
    changes: Option<Changes>,
    comparing: CancelToken,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    waker: Arc<dyn Fn() + Send + Sync>,
    opened_at: Option<f64>,
}

impl Drop for VersionsView {
    fn drop(&mut self) {
        self.comparing.cancel();
    }
}

impl VersionsView {
    pub fn new(path: PathBuf, waker: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::with_stores(path, waker, Stores::for_path)
    }

    /// Like [`Self::new`], looking in the stores `stores` returns.
    pub fn with_stores(
        path: PathBuf,
        waker: Arc<dyn Fn() + Send + Sync>,
        stores: impl FnOnce(&Path) -> Stores + Send + 'static,
    ) -> Self {
        let (tx, rx) = crossbeam_channel::unbounded();
        let view = Self {
            path: path.clone(),
            versions: None,
            selected: 0,
            changes: None,
            comparing: CancelToken::new(),
            tx,
            rx,
            waker,
            opened_at: None,
        };
        view.spawn(move || Some(Msg::Found(previous_versions::find(&path, &stores(&path)))));
        view
    }

    /// Runs `job` on a thread and hands its message to [`Self::pump`].
    fn spawn(&self, job: impl FnOnce() -> Option<Msg> + Send + 'static) {
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        let spawned = std::thread::Builder::new()
            .name("ferrite-versions".into())
            .spawn(move || {
                if let Some(msg) = job() {
                    let _ = tx.send(msg);
                    waker();
                }
            });
        if let Err(err) = spawned {
            log::warn!("could not look for previous versions: {err}");
        }
    }

    fn select(&mut self, index: usize) {
        self.selected = index;
        self.comparing.cancel();
        self.changes = None;
        let Some(version) = self.versions.as_ref().and_then(|v| v.get(index)) else {
            return;
        };
        if version.is_dir {
            self.changes = Some(Vec::new());
            return;
        }
        self.comparing = CancelToken::new();
        let (old, new) = (version.path.clone(), self.path.clone());
        let cancel = self.comparing.clone();
        self.spawn(move || compare(&old, &new, &cancel).map(|c| Msg::Changes(index, c)));
    }

    fn pump(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Found(versions) => {
                    self.versions = Some(versions);
                    self.select(0);
                }
                Msg::Changes(index, changes) if index == self.selected => {
                    self.changes = Some(changes);
                }
                Msg::Changes(..) => {}
            }
        }
    }

    /// Everything there is to show has arrived.
    pub fn is_ready(&self) -> bool {
        self.versions
            .as_ref()
            .is_some_and(|v| v.is_empty() || self.changes.is_some())
    }

    fn name(&self) -> String {
        let name = self.path.file_name().unwrap_or_default();
        name.to_string_lossy().into_owned()
    }

    fn restore(&self, version: &Version) -> Outcome {
        Outcome::Run {
            ops: previous_versions::plan_restore(&self.path, version),
            label: format!("Restored {} from {}", self.name(), date(version)),
            select: self.name(),
        }
    }

    fn copy(&self, version: &Version) -> Outcome {
        let op = previous_versions::plan_copy(&self.path, version);
        let name = match &op {
            Op::Copy { to, .. } => to.file_name().unwrap_or_default().to_string_lossy(),
            _ => "".into(),
        }
        .into_owned();
        Outcome::Run {
            label: format!("Copied the old version to {name}"),
            select: name,
            ops: vec![op],
        }
    }

    pub fn ui(&mut self, ctx: &Context, screen: Rect) -> Outcome {
        let opened_at = *self.opened_at.get_or_insert_with(|| ctx.input(|i| i.time));
        self.pump();
        let mut nav = Nav::read(ctx);
        let (copy, scroll) = ctx.input_mut(|i| {
            nav.delta += i.count_and_consume_key(Modifiers::NONE, Key::J) as isize;
            nav.delta -= i.count_and_consume_key(Modifiers::NONE, Key::K) as isize;
            let pages = i.count_and_consume_key(Modifiers::NONE, Key::PageUp) as f32
                - i.count_and_consume_key(Modifiers::NONE, Key::PageDown) as f32;
            (i.consume_key(Modifiers::NONE, Key::C), pages)
        });
        if nav.close {
            return Outcome::Close;
        }
        let count = self.versions.as_ref().map_or(0, Vec::len);
        let mut selected = nav.moved(self.selected, count);
        let width = (theme::PALETTE_WIDTH * 1.25).min(screen.width() - 40.0);
        let top = pos2(screen.center().x, screen.top() + screen.height() * 0.1);
        let room = screen.height() * 0.8 - 130.0;
        popup::show(
            ctx,
            Id::new("ferrite_versions"),
            top,
            width,
            opened_at,
            |ui| {
                ui.add_space(8.0);
                ui.label(
                    RichText::new(format!("  Previous versions of {}", self.name()))
                        .font(theme::ui_bold_font(theme::TITLE_FONT_SIZE))
                        .color(theme::text()),
                );
                finder::divider(ui);
                match &self.versions {
                    None => note(ui, "Looking…"),
                    Some(found) if found.is_empty() => {
                        note(ui, "No previous versions found.");
                        note(
                            ui,
                            "Windows keeps them while File History or System Protection is on.",
                        );
                    }
                    Some(found) => {
                        ScrollArea::vertical()
                            .id_salt("versions")
                            .max_height((room * 0.4).max(ROW))
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                for (i, version) in found.iter().enumerate() {
                                    let moved = nav.delta != 0;
                                    if row(ui, version, i == selected, moved) {
                                        selected = i;
                                    }
                                }
                            });
                        finder::divider(ui);
                        self.changes_ui(ui, room * 0.6, scroll);
                    }
                }
                finder::divider(ui);
                ui.add_space(6.0);
                let hint = if count == 0 {
                    "Esc closes"
                } else {
                    "Enter restores · C copies next to it · PgUp/PgDn scroll changes · Esc closes"
                };
                ui.label(
                    RichText::new(hint)
                        .font(theme::mono_font(theme::STATUS_FONT_SIZE))
                        .color(theme::text_dim()),
                );
                ui.add_space(4.0);
            },
        );
        if selected != self.selected {
            self.select(selected);
        }
        match self.versions.as_ref().and_then(|v| v.get(self.selected)) {
            Some(version) if nav.accept => self.restore(version),
            Some(version) if copy => self.copy(version),
            _ => Outcome::Open,
        }
    }

    fn changes_ui(&self, ui: &mut egui::Ui, height: f32, pages: f32) {
        let Some(changes) = &self.changes else {
            return note(ui, "Comparing…");
        };
        let font = theme::mono_font(theme::STATUS_FONT_SIZE);
        let line_height = ui.fonts_mut(|f| f.row_height(&font));
        ScrollArea::both()
            .id_salt(("changes", self.selected))
            .max_height(height)
            .auto_shrink([false, true])
            .show_rows(ui, line_height, changes.len(), |ui, range| {
                if pages != 0.0 {
                    ui.scroll_with_delta(vec2(0.0, pages * height * 0.9));
                }
                for (tone, text) in &changes[range] {
                    let color = match tone {
                        Tone::Plain => theme::text_dim(),
                        Tone::Added => theme::success(),
                        Tone::Removed => theme::peach(),
                    };
                    let text = RichText::new(text).font(font.clone()).color(color);
                    ui.add(egui::Label::new(text).extend());
                }
            });
    }
}

fn date(version: &Version) -> String {
    let since = version.modified.duration_since(UNIX_EPOCH);
    full_time(since.map_or(0, |d| d.as_secs() as i64))
}

fn note(ui: &mut egui::Ui, text: &str) {
    ui.label(
        RichText::new(format!("  {text}"))
            .font(theme::ui_font(theme::ROW_FONT_SIZE))
            .color(theme::text_dim()),
    );
}

/// One version; returns whether it was clicked.
fn row(ui: &mut egui::Ui, version: &Version, selected: bool, scroll_to: bool) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
    let painter = ui.painter();
    if selected {
        painter.rect_filled(rect, theme::ROW_RADIUS, theme::selection());
        if scroll_to {
            response.scroll_to_me(None);
        }
    }
    let source = match version.source {
        Source::ShadowCopy(n) => format!("shadow copy {n}"),
        Source::FileHistory => "File History".to_owned(),
    };
    let details = if version.is_dir {
        source
    } else {
        format!("{} · {source}", format_size(version.size))
    };
    let dim = if selected {
        theme::text()
    } else {
        theme::text_dim()
    };
    let y = rect.center().y;
    painter.text(
        pos2(rect.left() + 12.0, y),
        egui::Align2::LEFT_CENTER,
        date(version),
        theme::ui_font(theme::ROW_FONT_SIZE),
        theme::text(),
    );
    painter.text(
        pos2(rect.right() - 12.0, y),
        egui::Align2::RIGHT_CENTER,
        details,
        theme::mono_font(theme::STATUS_FONT_SIZE),
        dim,
    );
    response.clicked()
}

/// What changed from the file `old` to `new`; `None` if cancelled.
fn compare(old: &Path, new: &Path, cancel: &CancelToken) -> Option<Changes> {
    let read = |path| -> Option<Result<(Vec<String>, bool), String>> {
        Some(match load_text(path, cancel, Limits::default())? {
            Preview::Text { lines, truncated } => Ok((lines, truncated)),
            Preview::Empty => Ok((Vec::new(), false)),
            Preview::Failed(err) => Err(err),
            _ => Err("Not a text file: no comparison.".to_owned()),
        })
    };
    let plain = |text: String| (Tone::Plain, format!("  {text}"));
    let ((old, old_cut), (new, new_cut)) = match (read(old)?, read(new)?) {
        (Ok(old), Ok(new)) => (old, new),
        (Err(err), _) | (_, Err(err)) => return Some(vec![plain(err)]),
    };
    let mut out: Changes = line_diff::diff(&old, &new, CONTEXT_LINES)
        .into_iter()
        .map(|line| match line {
            Line::Same(text) => plain(text.to_owned()),
            Line::Removed(text) => (Tone::Removed, format!("- {text}")),
            Line::Added(text) => (Tone::Added, format!("+ {text}")),
            Line::Skipped(n) => plain(format!(
                "… {}",
                format_count(n, "equal line", "equal lines")
            )),
        })
        .collect();
    let cut = old_cut || new_cut;
    if out.is_empty() && !cut {
        out.push(plain("The text is the same.".to_owned()));
    }
    if cut {
        out.push(plain("Only the start of the file was compared.".to_owned()));
    }
    (!cancel.is_cancelled()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_text_files_and_says_when_it_cannot() {
        let tmp = tempfile::tempdir().unwrap();
        let file = |name: &str, bytes: &[u8]| {
            let path = tmp.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let (a, b) = (file("a", b"one\ntwo\n"), file("b", b"one\n2\n"));
        let cancel = CancelToken::new();
        let texts = |a: &Path, b: &Path| -> Vec<String> {
            let changes = compare(a, b, &cancel).unwrap();
            changes.into_iter().map(|(_, text)| text).collect()
        };
        assert_eq!(texts(&a, &b), ["  one", "- two", "+ 2"]);
        assert_eq!(texts(&a, &a), ["  The text is the same."]);
        let binary = file("c", b"\0\0");
        assert_eq!(texts(&binary, &a), ["  Not a text file: no comparison."]);
        cancel.cancel();
        assert!(compare(&a, &b, &cancel).is_none());
    }
}
