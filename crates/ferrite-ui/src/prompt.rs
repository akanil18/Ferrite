//! A one-line text prompt popup (e.g. the name for "Save workspace").

use egui::{Context, Id, Key, Modifiers, Rect, pos2};

use crate::{finder, popup, theme};

pub enum Outcome {
    Open,
    Close,
    Submit(String),
}

pub struct Prompt {
    pub text: String,
    placeholder: &'static str,
    hint: String,
    /// Shows dots, and keeps spaces at the ends.
    secret: bool,
    opened_at: Option<f64>,
}

impl Prompt {
    /// `hint` is a dim line under the field (what Enter will do).
    pub fn new(placeholder: &'static str, text: String, hint: String) -> Self {
        Self {
            text,
            placeholder,
            hint,
            secret: false,
            opened_at: None,
        }
    }

    /// For passwords.
    pub fn secret(mut self) -> Self {
        self.secret = true;
        self
    }

    pub fn ui(&mut self, ctx: &Context, screen: Rect) -> Outcome {
        let opened_at = *self.opened_at.get_or_insert_with(|| ctx.input(|i| i.time));
        let (esc, enter) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::Escape),
                i.consume_key(Modifiers::NONE, Key::Enter),
            )
        });
        if esc {
            return Outcome::Close;
        }
        if enter {
            let text = if self.secret {
                self.text.as_str()
            } else {
                self.text.trim()
            };
            return if text.is_empty() {
                Outcome::Close
            } else {
                Outcome::Submit(text.to_owned())
            };
        }
        let width = (theme::PALETTE_WIDTH * 0.8).min(screen.width() - 40.0);
        let top = pos2(screen.center().x, screen.top() + screen.height() * 0.16);
        let id = Id::new(("ferrite_prompt", self.placeholder));
        popup::show(ctx, id, top, width, opened_at, |ui| {
            let id = id.with("text");
            if self.secret {
                finder::secret_box(ui, id, &mut self.text, self.placeholder);
            } else {
                finder::query_box(ui, id, &mut self.text, self.placeholder);
            }
            finder::divider(ui);
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(&self.hint)
                    .font(theme::mono_font(theme::STATUS_FONT_SIZE))
                    .color(theme::text_dim()),
            );
            ui.add_space(4.0);
        });
        Outcome::Open
    }
}
