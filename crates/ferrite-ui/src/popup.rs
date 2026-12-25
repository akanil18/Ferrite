//! Shared look and motion for popups (palette, search, jump, dropdowns):
//! `popup` fill, 20 px corners, large soft shadow with a faint ember glow,
//! fading and scaling in from 96% to 100%.

use egui::emath::TSTransform;
use egui::{Area, Context, Frame, Id, LayerId, Margin, Order, Pos2, Stroke, Ui, Vec2};

use crate::theme;

/// The popup panel frame.
pub fn frame() -> Frame {
    Frame::new()
        .fill(theme::popup())
        .corner_radius(theme::POPUP_RADIUS)
        .shadow(theme::popup_shadow())
        .stroke(Stroke::new(1.0, theme::with_opacity(theme::ember(), 0.18)))
        .inner_margin(Margin::same(10))
}

/// Progress of the open animation (0 → 1, eased), given when it opened.
pub fn open_progress(ctx: &Context, opened_at: f64) -> f32 {
    if theme::reduce_motion() {
        return 1.0;
    }
    let now = ctx.input(|i| i.time);
    let t = ((now - opened_at) as f32 / theme::POPUP_ANIM_SECS).clamp(0.0, 1.0);
    if t < 1.0 {
        ctx.request_repaint();
    }
    theme::ease_out(t)
}

/// Shows a popup whose top-center sits at `top_center`, `width` wide.
pub fn show<R>(
    ctx: &Context,
    id: Id,
    top_center: Pos2,
    width: f32,
    opened_at: f64,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    let t = open_progress(ctx, opened_at);
    let pos = top_center - Vec2::new(width / 2.0, 0.0);
    let response = Area::new(id)
        .order(Order::Foreground)
        .fixed_pos(pos)
        .show(ctx, |ui| {
            ui.set_opacity(t);
            ui.set_width(width);
            frame().show(ui, add).inner
        });
    let scale = theme::POPUP_START_SCALE + (1.0 - theme::POPUP_START_SCALE) * t;
    let center = response.response.rect.center();
    let transform = TSTransform::new(center.to_vec2() * (1.0 - scale), scale);
    ctx.set_transform_layer(LayerId::new(Order::Foreground, id), transform);
    response.inner
}
