//! Renaming one item in place (F2): a text box over its row, with the name
//! before the extension selected. Applying goes through the same checks and
//! `Op::Move` plan as bulk rename, so collisions are caught and undo works.

use std::path::PathBuf;

use egui::text::{CCursor, CCursorRange};
use egui::{Rect, TextEdit, Ui, UiBuilder};
use ferrite_core::ops::Op;
use ferrite_core::rename::{self, RenameError};

use crate::theme;

#[derive(Debug)]
pub struct InlineRename {
    pub dir: PathBuf,
    /// The item's name before editing (how its row is found).
    pub old: String,
    pub text: String,
    is_dir: bool,
    /// Select the stem on the first frame.
    fresh: bool,
}

/// What applying the edit asks for.
#[derive(Debug, PartialEq)]
pub enum Apply {
    /// The name did not change.
    Unchanged,
    Rename {
        ops: Vec<Op>,
        new: String,
    },
}

impl InlineRename {
    pub fn new(dir: PathBuf, old: String, is_dir: bool) -> Self {
        Self {
            dir,
            text: old.clone(),
            old,
            is_dir,
            fresh: true,
        }
    }

    /// Characters selected at first: the name without its extension (all
    /// of a folder's name, or of a dotfile's).
    pub fn initial_selection(&self) -> usize {
        let name = &self.old;
        match name.rfind('.') {
            Some(i) if i > 0 && !self.is_dir => name[..i].chars().count(),
            _ => name.chars().count(),
        }
    }

    /// Checks the new name against `existing` (every name in the folder)
    /// and plans the move.
    pub fn apply(&self, existing: &[String]) -> Result<Apply, String> {
        let new = self.text.trim().to_owned();
        if new == self.old {
            return Ok(Apply::Unchanged);
        }
        let renames = rename::validate(std::slice::from_ref(&self.old), &new, existing)
            .map_err(|e| message(&e))?;
        if renames.is_empty() {
            return Ok(Apply::Unchanged);
        }
        Ok(Apply::Rename {
            ops: rename::plan(&self.dir, &renames),
            new,
        })
    }

    /// Draws the text box over `row` (the item's row rect).
    pub fn ui(&mut self, ui: &mut Ui, row: Rect) {
        let rect = row.shrink2(egui::vec2(theme::ROW_PILL_INSET_X, theme::ROW_PILL_INSET_Y));
        ui.painter()
            .rect_filled(rect, theme::ROW_RADIUS, theme::sunk());
        ui.painter().rect_stroke(
            rect,
            theme::ROW_RADIUS,
            egui::Stroke::new(1.5, theme::ember()),
            egui::StrokeKind::Inside,
        );
        // One line of text, centred in the row.
        let font = theme::mono_font(theme::ROW_FONT_SIZE);
        let line = ui.fonts_mut(|f| f.row_height(&font));
        let text_rect = Rect::from_center_size(
            rect.center(),
            egui::vec2(rect.width() - 24.0, line),
        );
        let mut area = ui.new_child(UiBuilder::new().max_rect(text_rect));
        area.visuals_mut().text_cursor.stroke.color = theme::ember();
        let id = ui.id().with("ferrite_inline_rename");
        let mut output = TextEdit::singleline(&mut self.text)
            .id(id)
            .font(font)
            .text_color(theme::text())
            .frame(egui::Frame::NONE)
            .desired_width(f32::INFINITY)
            .show(&mut area);
        if self.fresh {
            self.fresh = false;
            let end = self.initial_selection();
            output
                .state
                .cursor
                .set_char_range(Some(CCursorRange::two(CCursor::new(0), CCursor::new(end))));
            output.state.store(ui.ctx(), id);
        }
        output.response.response.request_focus();
    }
}

/// Bulk rename's messages talk about lines; here there is one name.
fn message(error: &RenameError) -> String {
    match error {
        RenameError::Empty { .. } | RenameError::LineCount { .. } => {
            "The name can't be empty".to_owned()
        }
        RenameError::Invalid { reason, .. } => {
            let mut reason = reason.clone();
            if let Some(first) = reason.get(..1) {
                reason.replace_range(..1, &first.to_uppercase());
            }
            reason
        }
        RenameError::Duplicate { name, .. } | RenameError::Collision { name, .. } => {
            format!("\"{name}\" already exists in this folder")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn selects_the_name_without_its_extension() {
        let at = |name: &str, dir| InlineRename::new("/x".into(), name.into(), dir);
        assert_eq!(at("report.final.pdf", false).initial_selection(), 12);
        assert_eq!(at(".gitignore", false).initial_selection(), 10);
        assert_eq!(at("Makefile", false).initial_selection(), 8);
        assert_eq!(at("v1.2", true).initial_selection(), 4);
        assert_eq!(at("zoë.txt", false).initial_selection(), 3);
    }

    #[test]
    fn checks_names_like_bulk_rename() {
        let existing = names(&["a.txt", "b.txt"]);
        let mut edit = InlineRename::new("/x".into(), "a.txt".into(), false);
        assert_eq!(edit.apply(&existing), Ok(Apply::Unchanged));
        edit.text = "b.txt".into();
        assert_eq!(
            edit.apply(&existing),
            Err("\"b.txt\" already exists in this folder".to_owned())
        );
        edit.text = "   ".into();
        assert_eq!(edit.apply(&existing), Err("The name can't be empty".into()));
        edit.text = " c.txt ".into();
        let Ok(Apply::Rename { ops, new }) = edit.apply(&existing) else {
            panic!("expected a rename");
        };
        assert_eq!(new, "c.txt");
        assert_eq!(
            ops,
            [Op::Move {
                from: PathBuf::from("/x/a.txt"),
                to: PathBuf::from("/x/c.txt")
            }]
        );
    }
}
