//! A yes/no popup, e.g. for things that can't be undone (deleting from the
//! Recycle Bin for good). Enter or Y confirms; Esc or N cancels.

use egui::{Context, Id, Key, Modifiers, Rect, RichText, pos2};

use crate::{finder, popup, theme};

pub enum Outcome {
    Open,
    Yes,
    No,
}

pub struct Confirm {
    title: String,
    detail: String,
    yes: &'static str,
    opened_at: Option<f64>,
}

impl Confirm {
    pub fn new(title: String, detail: String) -> Self {
        Self {
            title,
            detail,
            yes: "Delete for good (Y)",
            opened_at: None,
        }
    }

    /// The text of the button that goes ahead.
    pub fn yes_label(mut self, label: &'static str) -> Self {
        self.yes = label;
        self
    }

    pub fn ui(&mut self, ctx: &Context, screen: Rect) -> Outcome {
        let opened_at = *self.opened_at.get_or_insert_with(|| ctx.input(|i| i.time));
        let (yes, no) = ctx.input_mut(|i| {
            let yes =
                i.consume_key(Modifiers::NONE, Key::Enter) | i.consume_key(Modifiers::NONE, Key::Y);
            let no = i.consume_key(Modifiers::NONE, Key::Escape)
                | i.consume_key(Modifiers::NONE, Key::N);
            i.events.retain(|e| !matches!(e, egui::Event::Text(_)));
            (yes, no)
        });
        if no {
            return Outcome::No;
        }
        if yes {
            return Outcome::Yes;
        }
        let mut clicked = None;
        let width = (theme::PALETTE_WIDTH * 0.85).min(screen.width() - 40.0);
        let top = pos2(screen.center().x, screen.top() + screen.height() * 0.2);
        popup::show(
            ctx,
            Id::new("ferrite_confirm"),
            top,
            width,
            opened_at,
            |ui| {
                ui.add_space(8.0);
                ui.label(
                    RichText::new(format!("  {}", self.title))
                        .font(theme::ui_bold_font(theme::TITLE_FONT_SIZE))
                        .color(theme::text()),
                );
                finder::divider(ui);
                ui.add_space(6.0);
                ui.label(
                    RichText::new(&self.detail)
                        .font(theme::ui_font(theme::ROW_FONT_SIZE - 1.0))
                        .color(theme::text_dim()),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    for (label, answer, fill) in [
                        (self.yes, true, theme::selection()),
                        ("Cancel (Esc)", false, theme::bar()),
                    ] {
                        let text = RichText::new(label)
                            .font(theme::mono_font(theme::STATUS_FONT_SIZE))
                            .color(theme::text());
                        if ui.add(egui::Button::new(text).fill(fill)).clicked() {
                            clicked = Some(answer);
                        }
                    }
                });
                ui.add_space(4.0);
            },
        );
        match clicked {
            Some(true) => Outcome::Yes,
            Some(false) => Outcome::No,
            None => Outcome::Open,
        }
    }
}
