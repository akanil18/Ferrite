//! The "name already exists" dialog of a copy or move: Overwrite, Skip or
//! Keep both, for one name or (with "all") the rest of them.

use egui::{Context, Id, Key, Modifiers, Rect, RichText, pos2};
use ferrite_core::ops::OnClash;

use crate::file_ops::Conflict;
use crate::{finder, popup, theme};

pub enum Outcome {
    Open,
    Cancel,
    Choose { choice: OnClash, all: bool },
}

#[derive(Default)]
pub struct ConflictView {
    opened_at: Option<f64>,
    /// "Do this for every clash": toggled with A or the checkbox.
    pub all: bool,
}

const CHOICES: [(OnClash, Key, &str); 3] = [
    (
        OnClash::Overwrite,
        Key::O,
        "Overwrite (old one to the trash)",
    ),
    (OnClash::Skip, Key::S, "Skip"),
    (OnClash::KeepBoth, Key::K, "Keep both"),
];

impl ConflictView {
    pub fn ui(&mut self, ctx: &Context, screen: Rect, conflict: &Conflict) -> Outcome {
        let opened_at = *self.opened_at.get_or_insert_with(|| ctx.input(|i| i.time));
        let mut picked = None;
        let esc = ctx.input_mut(|i| {
            for (choice, key, _) in CHOICES {
                if i.consume_key(Modifiers::NONE, key) {
                    picked = Some(choice);
                }
            }
            if i.consume_key(Modifiers::NONE, Key::Enter) {
                picked = Some(OnClash::KeepBoth);
            }
            if i.consume_key(Modifiers::NONE, Key::A) {
                self.all = !self.all;
            }
            i.events.retain(|e| !matches!(e, egui::Event::Text(_)));
            i.consume_key(Modifiers::NONE, Key::Escape)
        });
        if esc {
            return Outcome::Cancel;
        }
        let Some(name) = conflict.current() else {
            return Outcome::Cancel;
        };
        let width = (theme::PALETTE_WIDTH * 0.9).min(screen.width() - 40.0);
        let top = pos2(screen.center().x, screen.top() + screen.height() * 0.18);
        let left = conflict.left();
        let verb = if conflict.transfer.copy {
            "Copying"
        } else {
            "Moving"
        };
        let folder = conflict.transfer.dest.file_name().map_or_else(
            || conflict.transfer.dest.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        popup::show(
            ctx,
            Id::new("ferrite_conflict"),
            top,
            width,
            opened_at,
            |ui| {
                ui.add_space(8.0);
                ui.label(
                    RichText::new(format!("  {verb} into {folder}: “{name}” already exists"))
                        .font(theme::ui_font(theme::ROW_FONT_SIZE))
                        .color(theme::text()),
                );
                finder::divider(ui);
                ui.add_space(6.0);
                for (choice, key, label) in CHOICES {
                    let text = RichText::new(format!("  {key:?}   {label}"))
                        .font(theme::mono_font(theme::STATUS_FONT_SIZE))
                        .color(theme::text());
                    if ui
                        .add(egui::Button::new(text).frame(false))
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        picked = Some(choice);
                    }
                }
                if left > 1 {
                    ui.add_space(4.0);
                    ui.checkbox(
                        &mut self.all,
                        RichText::new(format!("Do this for all {left} clashes (A)"))
                            .font(theme::mono_font(theme::STATUS_FONT_SIZE))
                            .color(theme::text_dim()),
                    );
                }
                finder::divider(ui);
                ui.add_space(6.0);
                ui.label(
                    RichText::new("Enter keeps both · Esc cancels the whole transfer")
                        .font(theme::mono_font(theme::STATUS_FONT_SIZE))
                        .color(theme::text_dim()),
                );
                ui.add_space(4.0);
            },
        );
        match picked {
            Some(choice) => Outcome::Choose {
                choice,
                all: self.all,
            },
            None => Outcome::Open,
        }
    }
}
