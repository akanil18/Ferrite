//! Asks what to do with a copy or move that a crash or power cut stopped:
//! finish it, undo it, or leave the files as they are.

use egui::{Context, Id, Key, Modifiers, Rect, RichText, pos2};

use crate::{finder, popup, theme};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Resume,
    RollBack,
    Leave,
}

#[derive(Default)]
pub struct RecoveryView {
    opened_at: Option<f64>,
}

const CHOICES: [(Choice, Key, &str); 3] = [
    (Choice::Resume, Key::R, "Resume where it stopped"),
    (Choice::RollBack, Key::U, "Undo what was done"),
    (Choice::Leave, Key::L, "Leave the files as they are"),
];

impl RecoveryView {
    /// Draws the popup for the job described by `job`; `Some` once answered.
    pub fn ui(&mut self, ctx: &Context, screen: Rect, job: &str) -> Option<Choice> {
        let opened_at = *self.opened_at.get_or_insert_with(|| ctx.input(|i| i.time));
        let mut picked = None;
        ctx.input_mut(|i| {
            for (choice, key, _) in CHOICES {
                if i.consume_key(Modifiers::NONE, key) {
                    picked = Some(choice);
                }
            }
            if i.consume_key(Modifiers::NONE, Key::Enter) {
                picked = Some(Choice::Resume);
            }
            i.events.retain(|e| !matches!(e, egui::Event::Text(_)));
        });
        let width = (theme::PALETTE_WIDTH * 0.9).min(screen.width() - 40.0);
        let top = pos2(screen.center().x, screen.top() + screen.height() * 0.18);
        popup::show(
            ctx,
            Id::new("ferrite_recovery"),
            top,
            width,
            opened_at,
            |ui| {
                ui.add_space(8.0);
                ui.label(
                    RichText::new("  Ferrite was closed before this was finished")
                        .font(theme::ui_bold_font(theme::TITLE_FONT_SIZE))
                        .color(theme::text()),
                );
                ui.label(
                    RichText::new(format!("  {job}"))
                        .font(theme::ui_font(theme::ROW_FONT_SIZE - 1.0))
                        .color(theme::text_dim()),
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
                finder::divider(ui);
                ui.add_space(6.0);
                ui.label(
                    RichText::new("Enter resumes · unfinished files go to the trash")
                        .font(theme::mono_font(theme::STATUS_FONT_SIZE))
                        .color(theme::text_dim()),
                );
                ui.add_space(4.0);
            },
        );
        picked
    }
}
