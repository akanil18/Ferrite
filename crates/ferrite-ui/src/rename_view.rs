//! Bulk rename (Ctrl+R): the selected names as an editable buffer, one per
//! line, with multi-cursor editing. `:w` or Ctrl+S validates and applies;
//! `:q` or Esc twice cancels.
//!
//! Keys: type to edit at every caret; Ctrl+Alt+Up/Down adds a caret above or
//! below; Alt+click adds a caret; Ctrl+Shift+L puts a caret on every line
//! (before the extension). Esc leaves insert mode, `:` opens the command line
//! (`:s/find/replace/g`, `:num Photo {n:03}`, `:lower`, `:upper`, `:title`).

use std::path::PathBuf;

use egui::{Align2, Context, Event, Key, Modifiers, Rect, Sense, Ui, pos2, vec2};
use ferrite_core::ops::Op;
use ferrite_core::rename::{self, RenameError};

use crate::multiedit::{Caret, MultiEdit};
use crate::theme;

const LINE_HEIGHT: f32 = 28.0;

/// What the session wants after a frame.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Editing,
    Cancel,
    /// Run these moves; select `select` afterwards.
    Apply {
        ops: Vec<Op>,
        count: usize,
        select: Option<String>,
    },
}

pub struct RenameSession {
    pub dir: PathBuf,
    pub old: Vec<String>,
    /// Every name in the folder, for collision checks.
    existing: Vec<String>,
    pub editor: MultiEdit,
    pub error: Option<RenameError>,
    insert_mode: bool,
    command: Option<String>,
    /// A command's problem, until the next edit.
    notice: Option<String>,
    /// Index (into `old`) of the item that was selected when renaming began.
    focus: usize,
}

impl RenameSession {
    pub fn new(dir: PathBuf, old: Vec<String>, existing: Vec<String>, focus: usize) -> Self {
        let mut editor = MultiEdit::new(old.clone());
        let col = old.get(focus).map_or(0, |n| n.chars().count());
        editor.set_caret(Caret { line: focus, col });
        Self {
            editor,
            dir,
            old,
            existing,
            error: None,
            insert_mode: true,
            command: None,
            notice: None,
            focus,
        }
    }

    /// Validates the buffer; on success returns the moves to run.
    pub fn apply(&mut self) -> Outcome {
        match rename::validate(&self.old, &self.editor.text(), &self.existing) {
            Err(e) => {
                self.error = Some(e);
                Outcome::Editing
            }
            Ok(renames) if renames.is_empty() => Outcome::Cancel,
            Ok(renames) => {
                let text = self.editor.text();
                let select = text
                    .lines()
                    .nth(self.focus)
                    .map(|s| s.trim_end_matches('\r').to_owned());
                Outcome::Apply {
                    count: renames.len(),
                    ops: rename::plan(&self.dir, &renames),
                    select,
                }
            }
        }
    }

    /// Handles this frame's keyboard input.
    pub fn handle_input(&mut self, ctx: &Context) -> Outcome {
        let events = ctx.input(|i| i.events.clone());
        for event in events {
            let outcome = match event {
                Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => self.key(key, modifiers),
                Event::Text(text) => self.text(&text),
                Event::Paste(text) if self.insert_mode && self.command.is_none() => {
                    self.edit(|e| e.insert(&text));
                    Outcome::Editing
                }
                _ => Outcome::Editing,
            };
            if outcome != Outcome::Editing {
                return outcome;
            }
        }
        Outcome::Editing
    }

    /// `:s/…/…/g`, `:num …`, `:lower`, `:upper`, `:title` rewrite every
    /// line; anything else shows an error.
    fn run_command(&mut self, cmd: &str) {
        match rename::transform(&self.editor.lines, cmd) {
            Ok(Some(lines)) => self.edit(|e| e.replace_lines(lines)),
            Ok(None) => self.notice = Some(format!("Unknown command :{cmd}")),
            Err(e) => self.notice = Some(e),
        }
    }

    fn edit(&mut self, f: impl FnOnce(&mut MultiEdit)) {
        f(&mut self.editor);
        self.error = None;
        self.notice = None;
    }

    fn key(&mut self, key: Key, m: Modifiers) -> Outcome {
        if m.command && key == Key::S {
            return self.apply();
        }
        if let Some(cmd) = &mut self.command {
            match key {
                Key::Escape => self.command = None,
                Key::Backspace => {
                    if cmd.pop().is_none() {
                        self.command = None;
                    }
                }
                Key::Enter => {
                    let cmd = self.command.take().unwrap_or_default();
                    return match cmd.trim() {
                        "w" | "wq" | "x" => self.apply(),
                        "q" | "q!" => Outcome::Cancel,
                        other => {
                            self.run_command(other);
                            Outcome::Editing
                        }
                    };
                }
                _ => {}
            }
            return Outcome::Editing;
        }
        match key {
            Key::Escape if self.insert_mode => self.insert_mode = false,
            Key::Escape => return Outcome::Cancel,
            Key::ArrowUp if m.command && m.alt => self.editor.add_caret_vertical(false),
            Key::ArrowDown if m.command && m.alt => self.editor.add_caret_vertical(true),
            Key::L if m.command && m.shift => self.editor.caret_on_every_line(),
            Key::ArrowLeft => self.editor.move_left(),
            Key::ArrowRight => self.editor.move_right(),
            Key::ArrowUp => self.editor.move_vertical(false),
            Key::ArrowDown => self.editor.move_vertical(true),
            Key::Home => self.editor.home(),
            Key::End => self.editor.end(),
            Key::Backspace if self.insert_mode => self.edit(MultiEdit::backspace),
            Key::Delete if self.insert_mode => self.edit(MultiEdit::delete),
            _ => {}
        }
        Outcome::Editing
    }

    fn text(&mut self, text: &str) -> Outcome {
        if let Some(cmd) = &mut self.command {
            cmd.push_str(text);
        } else if self.insert_mode {
            self.edit(|e| e.insert(text));
        } else {
            match text {
                ":" => self.command = Some(String::new()),
                "i" | "a" => self.insert_mode = true,
                "h" => self.editor.move_left(),
                "l" => self.editor.move_right(),
                "j" => self.editor.move_vertical(true),
                "k" => self.editor.move_vertical(false),
                _ => {}
            }
        }
        Outcome::Editing
    }

    /// Draws the editor in `rect` (the preview area) and handles clicks.
    pub fn ui(&mut self, ui: &mut Ui, rect: Rect) {
        let painter = ui.painter().clone();
        painter.rect_filled(rect, 0, theme::sunk());
        let inner = rect.shrink(theme::PREVIEW_PADDING);
        painter.text(
            inner.left_top(),
            Align2::LEFT_TOP,
            format!(
                "Rename {} {}",
                self.old.len(),
                if self.old.len() == 1 { "item" } else { "items" }
            ),
            theme::ui_bold_font(theme::PREVIEW_TITLE_FONT_SIZE),
            theme::text(),
        );
        painter.text(
            inner.left_top() + vec2(0.0, 24.0),
            Align2::LEFT_TOP,
            ":w or Ctrl+S applies  ·  :q cancels  ·  :s/a/b/g  :num {n:03}  :lower  ·  Ctrl+Alt+↓ adds a caret",
            theme::mono_font(theme::STATUS_FONT_SIZE - 1.0),
            theme::text_dim(),
        );

        let font = theme::mono_font(theme::PATH_FONT_SIZE);
        let char_w = painter
            .layout_no_wrap("0".into(), font.clone(), theme::text())
            .size()
            .x;
        let gutter = char_w * 3.0 + 14.0;
        let top = inner.top() + 60.0;
        let text_left = inner.left() + gutter;
        let error_line = self.error.as_ref().and_then(RenameError::line);

        let response = ui.interact(
            Rect::from_min_max(pos2(inner.left(), top), inner.max),
            egui::Id::new("ferrite_rename_area"),
            Sense::click(),
        );
        if response.clicked()
            && let Some(p) = response.interact_pointer_pos()
        {
            let line = ((p.y - top) / LINE_HEIGHT).floor().max(0.0) as usize;
            let col = ((p.x - text_left) / char_w).round().max(0.0) as usize;
            let caret = Caret { line, col };
            if ui.input(|i| i.modifiers.alt) {
                self.editor.add_caret(caret);
            } else {
                self.editor.set_caret(caret);
            }
        }

        for (i, line) in self.editor.lines.iter().enumerate() {
            let y = top + i as f32 * LINE_HEIGHT;
            if y > inner.bottom() - 40.0 {
                break;
            }
            let row = Rect::from_min_size(
                pos2(inner.left() - 6.0, y),
                vec2(inner.width() + 12.0, LINE_HEIGHT),
            );
            if error_line == Some(i + 1) {
                painter.rect_filled(row, 6, theme::with_opacity(theme::peach(), 0.15));
            }
            painter.text(
                pos2(inner.left() + gutter - 14.0, row.center().y),
                Align2::RIGHT_CENTER,
                i + 1,
                font.clone(),
                theme::with_opacity(theme::text(), 0.3),
            );
            let changed = self.old.get(i).is_some_and(|o| o != line);
            painter.text(
                pos2(text_left, row.center().y),
                Align2::LEFT_CENTER,
                line,
                font.clone(),
                if changed {
                    theme::success()
                } else {
                    theme::text()
                },
            );
            if changed && let Some(old) = self.old.get(i) {
                painter.text(
                    pos2(inner.right(), row.center().y),
                    Align2::RIGHT_CENTER,
                    format!("was {old}"),
                    theme::mono_font(theme::STATUS_FONT_SIZE - 1.0),
                    theme::with_opacity(theme::text(), 0.35),
                );
            }
        }
        for c in self.editor.carets() {
            let x = text_left + c.col as f32 * char_w;
            let y = top + c.line as f32 * LINE_HEIGHT;
            let w = if self.insert_mode { 2.0 } else { char_w };
            painter.rect_filled(
                Rect::from_min_size(pos2(x, y + 5.0), vec2(w, LINE_HEIGHT - 10.0)),
                1,
                theme::with_opacity(theme::ember(), if self.insert_mode { 1.0 } else { 0.6 }),
            );
        }

        // Footer: mode / command line / error.
        let footer = pos2(inner.left(), inner.bottom());
        let (text, color) = if let Some(cmd) = &self.command {
            (format!(":{cmd}"), theme::text())
        } else if let Some(e) = &self.error {
            (e.to_string(), theme::peach())
        } else if let Some(n) = &self.notice {
            (n.clone(), theme::peach())
        } else if self.insert_mode {
            ("-- INSERT --".to_owned(), theme::text_dim())
        } else {
            (
                "-- NORMAL --  (:w apply, :q cancel, i edit)".to_owned(),
                theme::text_dim(),
            )
        };
        painter.text(
            footer,
            Align2::LEFT_BOTTOM,
            text,
            theme::mono_font(theme::STATUS_FONT_SIZE),
            color,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> RenameSession {
        let names: Vec<String> = ["a.txt", "b.txt"].map(String::from).to_vec();
        let mut existing = names.clone();
        existing.push("taken.txt".into());
        RenameSession::new(PathBuf::from("d"), names, existing, 1)
    }

    #[test]
    fn apply_plans_moves_and_selects_the_focused_item() {
        let mut s = session();
        s.editor.caret_on_every_line();
        s.editor.insert("2");
        let Outcome::Apply { ops, count, select } = s.apply() else {
            panic!()
        };
        assert_eq!(count, 2);
        assert_eq!(ops.len(), 2);
        assert_eq!(select.as_deref(), Some("b2.txt"));
    }

    #[test]
    fn errors_keep_editing_and_clear_on_edit() {
        let mut s = session();
        s.editor = MultiEdit::new(vec!["taken.txt".into(), "b.txt".into()]);
        assert_eq!(s.apply(), Outcome::Editing);
        assert!(matches!(
            s.error,
            Some(RenameError::Collision { line: 1, .. })
        ));
        s.edit(|e| e.insert("x"));
        assert!(s.error.is_none());
    }

    #[test]
    fn unchanged_buffer_just_closes() {
        assert_eq!(session().apply(), Outcome::Cancel);
    }

    #[test]
    fn transform_commands_rewrite_every_line() {
        let mut s = session();
        s.key(Key::Escape, Modifiers::NONE);
        let type_cmd = |s: &mut RenameSession, cmd: &str| {
            s.text(":");
            s.text(cmd);
            s.key(Key::Enter, Modifiers::NONE)
        };
        let before = s.editor.lines.clone();
        assert_eq!(type_cmd(&mut s, "upper"), Outcome::Editing);
        let upper: Vec<String> = before.iter().map(|l| l.to_uppercase()).collect();
        assert_eq!(s.editor.lines, upper);
        type_cmd(&mut s, "num f{n:02}");
        assert!(s.editor.lines[0].starts_with("f01"), "{:?}", s.editor.lines);
        type_cmd(&mut s, "bogus");
        assert_eq!(s.notice.as_deref(), Some("Unknown command :bogus"));
        type_cmd(&mut s, "s/(/x/");
        assert!(s.notice.as_deref().unwrap().starts_with("s:"));
        type_cmd(&mut s, "s/f0/g/");
        assert!(s.notice.is_none() && s.editor.lines[0].starts_with("g1"));
    }

    #[test]
    fn vim_commands() {
        let mut s = session();
        assert_eq!(s.key(Key::Escape, Modifiers::NONE), Outcome::Editing);
        assert!(!s.insert_mode);
        s.text(":");
        s.text("q");
        assert_eq!(s.key(Key::Enter, Modifiers::NONE), Outcome::Cancel);
        let mut s = session();
        s.key(Key::Escape, Modifiers::NONE);
        assert_eq!(s.key(Key::Escape, Modifiers::NONE), Outcome::Cancel);
        let mut s = session();
        s.text("X");
        assert!(matches!(
            s.key(Key::S, Modifiers::COMMAND),
            Outcome::Apply { .. }
        ));
    }
}
