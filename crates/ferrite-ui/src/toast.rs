//! Short messages at the bottom of the window ("Undone: …", errors).

use std::path::PathBuf;

use egui::{Context, Id, Order, Pos2, Rect, Sense, Vec2, pos2, vec2};

use crate::theme;

const LIFETIME: f64 = 3.0;
const FADE: f64 = 0.25;
/// Toasts you can click stay longer.
const LINK_LIFETIME: f64 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Debug)]
struct Toast {
    text: String,
    kind: ToastKind,
    created: Option<f64>,
    /// Clicking the toast opens this folder.
    link: Option<PathBuf>,
    /// Progress toasts are updated in place under this key.
    key: Option<String>,
}

impl Toast {
    fn lifetime(&self) -> f64 {
        if self.link.is_some() {
            LINK_LIFETIME
        } else {
            LIFETIME
        }
    }
}

#[derive(Default)]
pub struct Toasts {
    items: Vec<Toast>,
}

impl Toasts {
    pub fn info(&mut self, text: impl Into<String>) {
        self.push(text.into(), ToastKind::Info);
    }

    /// Something worth knowing that may sort itself out (amber).
    pub fn warn(&mut self, text: impl Into<String>) {
        self.push(text.into(), ToastKind::Warning);
    }

    pub fn error(&mut self, text: impl Into<String>) {
        self.push(text.into(), ToastKind::Error);
    }

    /// A toast that opens `folder` when clicked.
    pub fn link(&mut self, text: impl Into<String>, folder: PathBuf) {
        self.push(text.into(), ToastKind::Info);
        if let Some(t) = self.items.last_mut() {
            t.link = Some(folder);
        }
    }

    fn push(&mut self, text: String, kind: ToastKind) {
        self.items.push(Toast {
            text,
            kind,
            created: None,
            link: None,
            key: None,
        });
        if self.items.len() > 4 {
            self.items.remove(0);
        }
    }

    /// Shows `text` as the progress of `key`, replacing its last update
    /// (and keeping it up).
    pub fn progress(&mut self, key: &str, text: impl Into<String>) {
        let text = text.into();
        if let Some(t) = self
            .items
            .iter_mut()
            .find(|t| t.key.as_deref() == Some(key))
        {
            t.text = text;
            t.created = None;
            return;
        }
        self.push(text, ToastKind::Info);
        if let Some(last) = self.items.last_mut() {
            last.key = Some(key.to_owned());
        }
    }

    /// Lets the progress toast of `key` go (it fades as usual).
    pub fn end_progress(&mut self, key: &str) {
        for t in &mut self.items {
            if t.key.as_deref() == Some(key) {
                t.key = None;
            }
        }
    }

    /// Latest toast text, for tests.
    pub fn last(&self) -> Option<&str> {
        self.items.last().map(|t| t.text.as_str())
    }

    /// Draws the toasts stacked upwards from `bottom_center`. Returns the
    /// folder of a clicked link toast.
    pub fn show(&mut self, ctx: &Context, area: Rect) -> Option<PathBuf> {
        let now = ctx.input(|i| i.time);
        for t in &mut self.items {
            t.created.get_or_insert(now);
        }
        self.items
            .retain(|t| now - t.created.unwrap_or(now) < t.lifetime());
        if self.items.is_empty() {
            return None;
        }
        let mut opened = None;
        ctx.request_repaint_after(std::time::Duration::from_millis(50));

        let mut y = area.bottom() - 14.0;
        for (i, t) in self.items.iter().enumerate().rev() {
            let age = now - t.created.unwrap_or(now);
            let alpha = (age / FADE)
                .min((t.lifetime() - age) / FADE)
                .clamp(0.0, 1.0) as f32;
            let painter = ctx.layer_painter(egui::LayerId::new(
                Order::Tooltip,
                Id::new(("ferrite_toast", i)),
            ));
            let galley = painter.layout_no_wrap(
                t.text.clone(),
                theme::ui_font(theme::STATUS_FONT_SIZE + 1.0),
                theme::text(),
            );
            let size = galley.size() + vec2(36.0, 20.0);
            let rect = Rect::from_min_size(pos2(area.center().x - size.x / 2.0, y - size.y), size);
            let accent = match t.kind {
                ToastKind::Info => theme::ember(),
                ToastKind::Warning => theme::git_modified(),
                ToastKind::Error => theme::peach(),
            };
            painter.rect_filled(
                rect.translate(Vec2::new(0.0, 6.0)),
                theme::CHIP_RADIUS,
                egui::Color32::from_black_alpha((110.0 * alpha) as u8),
            );
            painter.rect_filled(
                rect,
                theme::CHIP_RADIUS,
                theme::with_opacity(theme::popup(), alpha),
            );
            painter.rect_stroke(
                rect,
                theme::CHIP_RADIUS,
                egui::Stroke::new(1.0, theme::with_opacity(accent, 0.5 * alpha)),
                egui::StrokeKind::Inside,
            );
            painter.circle_filled(
                Pos2::new(rect.left() + 14.0, rect.center().y),
                3.0,
                theme::with_opacity(accent, alpha),
            );
            painter.galley_with_override_text_color(
                pos2(rect.left() + 24.0, rect.center().y - galley.size().y / 2.0),
                galley,
                theme::with_opacity(theme::text(), alpha),
            );
            if let Some(folder) = &t.link {
                let area = egui::Area::new(Id::new(("ferrite_toast_link", i)))
                    .order(Order::Tooltip)
                    .fixed_pos(rect.min);
                let clicked = area
                    .show(ctx, |ui| {
                        ui.allocate_exact_size(rect.size(), Sense::click())
                            .1
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                    })
                    .inner;
                if clicked {
                    opened = Some(folder.clone());
                }
            }
            y = rect.top() - 8.0;
        }
        if let Some(folder) = &opened {
            self.items.retain(|t| t.link.as_ref() != Some(folder));
        }
        opened
    }
}
