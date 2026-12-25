//! Window chrome: the frameless window body, title bar, path bar and status bar.
//!
//! Ferrite draws its own title bar (logo, tabs, mode badge, window buttons),
//! so the OS window is undecorated and this module also handles dragging,
//! double-click maximize and edge resizing.

use egui::{
    Align2, CentralPanel, CornerRadius, CursorIcon, Frame, Id, Panel, Rect, ResizeDirection, Sense,
    Stroke, StrokeKind, Ui, Vec2, ViewportCommand, pos2, vec2,
};

use crate::theme;

/// Vim-style editing mode shown in the title bar badge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Normal,
    Visual,
}

impl Mode {
    fn label(self) -> &'static str {
        match self {
            Mode::Normal => "NORMAL",
            Mode::Visual => "VISUAL",
        }
    }

    fn color(self) -> egui::Color32 {
        match self {
            Mode::Normal => theme::teal(),
            Mode::Visual => theme::selection(),
        }
    }
}

/// What the chrome displays. Owned by the app, read-only here.
#[derive(Clone, Debug, Default)]
pub struct Shell {
    pub tabs: Vec<String>,
    pub active_tab: usize,
    pub breadcrumb: Vec<String>,
    pub mode: Mode,
    /// Left side of the status bar: item count and context.
    pub status: String,
    /// Shows "Loading" instead of "Ready" on the right of the status bar.
    pub busy: bool,
    /// The path editor is open, so the breadcrumb is not drawn.
    pub path_editing: bool,
    /// The command bar is on: it gets its own strip under the path bar,
    /// and the path bar leaves room for back, forward and up.
    pub toolbar: bool,
    /// Right side of the path bar (git branch, ahead/behind).
    pub path_extra: Option<String>,
    /// Dimmed text after `path_extra`: counts against a guessed base.
    pub path_extra_dim: Option<String>,
}

/// Where things went, from [`begin`]; pass it to [`end`].
#[derive(Clone, Copy, Debug)]
pub struct Layout {
    /// The path bar; the app draws the path editor here while editing.
    pub path_bar: Rect,
    /// Space between the path bar and the status bar.
    pub body: Rect,
    /// The status bar (toasts sit just above it).
    pub status_bar: Rect,
    /// The breadcrumb was clicked this frame (start editing the path).
    pub breadcrumb_clicked: bool,
    /// A tab pill was clicked this frame.
    pub tab_clicked: Option<usize>,
    /// A tab was dragged off the tab strip this frame (open it in a new
    /// window).
    pub tab_detached: Option<usize>,
    /// The command bar's strip, when it is on.
    pub toolbar: Option<Rect>,
    window: Rect,
    radius: u8,
    maximized: bool,
}

/// Draws the window frame, title bar, path bar and status bar, and returns
/// where the body goes. Draw the body, then call [`end`].
pub fn begin(ui: &mut Ui, shell: &Shell) -> Layout {
    let maximized = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
    let radius = if maximized { 0 } else { theme::WINDOW_RADIUS };
    let window = ui.max_rect();

    ui.painter().rect_filled(window, radius, theme::panel());

    let (tab_clicked, tab_detached) = Panel::top("ferrite_title_bar")
        .exact_size(theme::TITLE_BAR_HEIGHT)
        .frame(Frame::new().fill(theme::bar()).corner_radius(top(radius)))
        .show(ui, |ui| title_bar(ui, shell, maximized, window))
        .inner;

    let path = Panel::top("ferrite_path_bar")
        .exact_size(theme::PATH_BAR_HEIGHT)
        .frame(Frame::new().fill(theme::bar()))
        .show(ui, |ui| path_bar(ui, shell));

    let toolbar = shell.toolbar.then(|| {
        Panel::top("ferrite_toolbar")
            .exact_size(theme::TOOLBAR_HEIGHT)
            .frame(Frame::new().fill(theme::bar()))
            .show(ui, |ui| ui.max_rect())
            .inner
    });

    let status = Panel::bottom("ferrite_status_bar")
        .exact_size(theme::STATUS_BAR_HEIGHT)
        .frame(
            Frame::new()
                .fill(theme::status())
                .corner_radius(bottom(radius)),
        )
        .show(ui, |ui| {
            status_bar(ui, &shell.status, shell.busy);
            ui.max_rect()
        });

    let body = CentralPanel::no_frame().show(ui, |ui| ui.max_rect()).inner;
    Layout {
        path_bar: path.inner.0,
        breadcrumb_clicked: path.inner.1,
        tab_clicked,
        tab_detached,
        toolbar,
        body,
        status_bar: status.inner,
        window,
        radius,
        maximized,
    }
}

/// Finishes the frame: window outline and resize handles (on top of the body).
pub fn end(ui: &mut Ui, layout: &Layout) {
    ui.painter().rect_stroke(
        layout.window,
        layout.radius,
        Stroke::new(1.0, theme::bg_app()),
        StrokeKind::Inside,
    );
    if !layout.maximized {
        resize_handles(ui, layout.window);
    }
}

fn top(r: u8) -> CornerRadius {
    CornerRadius {
        nw: r,
        ne: r,
        sw: 0,
        se: 0,
    }
}

fn bottom(r: u8) -> CornerRadius {
    CornerRadius {
        nw: 0,
        ne: 0,
        sw: r,
        se: r,
    }
}

// ---------------------------------------------------------------------------
// Title bar
// ---------------------------------------------------------------------------

/// Returns the tab clicked and the tab dragged off the strip, if any.
fn title_bar(
    ui: &mut Ui,
    shell: &Shell,
    maximized: bool,
    window: Rect,
) -> (Option<usize>, Option<usize>) {
    let bar = ui.max_rect();

    // Registered first so every widget drawn afterwards sits on top of it.
    let drag = ui.interact(bar, Id::new("ferrite_title_drag"), Sense::click_and_drag());
    if drag.double_clicked() {
        ui.ctx()
            .send_viewport_cmd(ViewportCommand::Maximized(!maximized));
    } else if drag.drag_started() {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    } else if drag.secondary_clicked() {
        // Restore, Move, Size, Minimize, Maximize, Close (Windows).
        ferrite_core::window_frame::show_system_menu(true);
    }

    let mut x = bar.left() + theme::BAR_PADDING_X;
    x = logo_mark(ui, x, bar.center().y) + 12.0;
    let title = ui.painter().text(
        pos2(x, bar.center().y),
        Align2::LEFT_CENTER,
        "Ferrite",
        theme::ui_bold_font(theme::TITLE_FONT_SIZE),
        theme::text(),
    );
    x = title.right() + 22.0;
    let mut clicked = None;
    let mut detached = None;
    for (i, tab) in shell.tabs.iter().enumerate() {
        let rect = tab_pill(ui, x, bar.center().y, tab, i == shell.active_tab);
        let response = ui.interact(rect, Id::new(("ferrite_tab", i)), Sense::click_and_drag());
        if response.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        }
        if response.drag_stopped() && shell.tabs.len() > 1 {
            let pointer = ui.ctx().input(|i| i.pointer.latest_pos());
            if crate::new_window::detaches(pointer, bar.bottom(), window) {
                detached = Some(i);
            }
        }
        if response.hovered() && i != shell.active_tab {
            ui.painter()
                .rect_filled(rect, theme::CHIP_RADIUS, theme::hover_fill());
        }
        if response.clicked() {
            clicked = Some(i);
        }
        x = rect.right() + 6.0;
    }

    let right = window_buttons(ui, bar, maximized);
    mode_badge(ui, right - 14.0, bar.center().y, shell.mode);
    (clicked, detached)
}

/// Rounded ember square with a darker `selection` bottom edge. Returns its right edge.
fn logo_mark(ui: &Ui, left: f32, cy: f32) -> f32 {
    let size = theme::LOGO_SIZE;
    let rect = Rect::from_min_size(pos2(left, cy - size / 2.0), Vec2::splat(size));
    let face = Rect::from_min_max(rect.min, pos2(rect.max.x, rect.max.y - theme::LOGO_EDGE));
    let painter = ui.painter();
    painter.rect_filled(rect, theme::ROW_RADIUS, theme::selection());
    painter.rect_filled(face, theme::ROW_RADIUS, theme::ember());
    rect.right()
}

/// Draws one tab pill and returns its rect.
fn tab_pill(ui: &Ui, left: f32, cy: f32, label: &str, active: bool) -> Rect {
    let color = if active {
        theme::text()
    } else {
        theme::text_dim()
    };
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        theme::ui_font(theme::TITLE_FONT_SIZE),
        color,
    );
    let rect = Rect::from_min_size(pos2(left, cy - 15.0), vec2(galley.size().x + 28.0, 30.0));
    if active {
        ui.painter().rect_filled(
            rect,
            theme::CHIP_RADIUS,
            theme::with_opacity(theme::ember(), theme::ACTIVE_TAB_OPACITY),
        );
    }
    let text_pos = rect.center() - galley.size() / 2.0;
    ui.painter().galley(text_pos, galley, color);
    rect
}

/// Draws the NORMAL / VISUAL badge right-aligned at `right`.
fn mode_badge(ui: &Ui, right: f32, cy: f32, mode: Mode) {
    let galley = ui.painter().layout_no_wrap(
        mode.label().to_owned(),
        theme::mono_medium_font(theme::BADGE_FONT_SIZE),
        theme::text(),
    );
    let size = vec2(galley.size().x + 20.0, 24.0);
    let rect = Rect::from_min_size(pos2(right - size.x, cy - size.y / 2.0), size);
    ui.painter()
        .rect_filled(rect, theme::ROW_RADIUS, mode.color());
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, theme::text());
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WindowButton {
    Minimize,
    Maximize,
    Close,
}

/// Draws minimize / maximize / close and returns the left edge of the group.
fn window_buttons(ui: &mut Ui, bar: Rect, maximized: bool) -> f32 {
    let size = vec2(36.0, 30.0);
    let mut right = bar.right() - theme::BAR_PADDING_X + 6.0;
    for kind in [
        WindowButton::Close,
        WindowButton::Maximize,
        WindowButton::Minimize,
    ] {
        let rect = Rect::from_min_size(pos2(right - size.x, bar.center().y - size.y / 2.0), size);
        if kind == WindowButton::Maximize {
            // Windows learns where it is, for the Snap Layouts flyout.
            let ppp = ui.ctx().pixels_per_point();
            let r = [rect.left(), rect.top(), rect.right(), rect.bottom()];
            ferrite_core::window_frame::set_max_button(Some(r), ppp);
        }
        if window_button(ui, rect, kind) {
            let cmd = match kind {
                WindowButton::Minimize => ViewportCommand::Minimized(true),
                WindowButton::Maximize => ViewportCommand::Maximized(!maximized),
                WindowButton::Close => ViewportCommand::Close,
            };
            ui.ctx().send_viewport_cmd(cmd);
        }
        right = rect.left() - 2.0;
    }
    right
}

fn window_button(ui: &mut Ui, rect: Rect, kind: WindowButton) -> bool {
    let id = Id::new(("ferrite_window_button", kind as u8));
    let response = ui.interact(rect, id, Sense::click());
    response.widget_info(|| {
        let name = match kind {
            WindowButton::Minimize => "Minimize",
            WindowButton::Maximize => "Maximize",
            WindowButton::Close => "Close",
        };
        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, name)
    });
    // Over maximize, Windows reports the pointer as non-client (Snap Layouts).
    let hovered = response.hovered()
        || (kind == WindowButton::Maximize && ferrite_core::window_frame::max_button_hovered());
    if hovered {
        let fill = match kind {
            WindowButton::Close => theme::selection(),
            _ => theme::popup(),
        };
        ui.painter().rect_filled(rect, theme::ROW_RADIUS, fill);
    }
    let color = if hovered {
        theme::text()
    } else {
        theme::text_dim()
    };
    let stroke = Stroke::new(1.3, color);
    let c = rect.center();
    let h = 5.0;
    let painter = ui.painter();
    match kind {
        WindowButton::Minimize => {
            painter.hline((c.x - h)..=(c.x + h), c.y, stroke);
        }
        WindowButton::Maximize => {
            let r = Rect::from_center_size(c, Vec2::splat(2.0 * h));
            painter.rect_stroke(r, 2, stroke, StrokeKind::Middle);
        }
        WindowButton::Close => {
            painter.line_segment([pos2(c.x - h, c.y - h), pos2(c.x + h, c.y + h)], stroke);
            painter.line_segment([pos2(c.x - h, c.y + h), pos2(c.x + h, c.y - h)], stroke);
        }
    }
    response.clicked()
}

// ---------------------------------------------------------------------------
// Path bar and status bar
// ---------------------------------------------------------------------------

/// Breadcrumb in DM Mono; the last segment is drawn in ember.
/// Breadcrumb (unless editing) and the right-aligned extra text. Returns the
/// bar rect and whether it was clicked.
fn path_bar(ui: &mut Ui, shell: &Shell) -> (Rect, bool) {
    let full = ui.max_rect();
    // Back, forward and up sit at the left while the toolbar is on.
    let bar = if shell.toolbar {
        full.with_min_x(full.left() + theme::NAV_WIDTH)
    } else {
        full
    };
    let mut right = bar.right() - theme::BAR_PADDING_X;
    let font = theme::mono_font(theme::STATUS_FONT_SIZE);
    if let Some(dim) = &shell.path_extra_dim {
        let r = ui.painter().text(
            pos2(right, bar.center().y),
            Align2::RIGHT_CENTER,
            dim,
            font.clone(),
            theme::text_dim(),
        );
        right = r.left() - 8.0;
    }
    if let Some(extra) = &shell.path_extra {
        ui.painter().text(
            pos2(right, bar.center().y),
            Align2::RIGHT_CENTER,
            extra,
            font,
            theme::success(),
        );
    }
    if shell.path_editing {
        return (bar, false);
    }
    let response = ui
        .interact(bar, Id::new("ferrite_breadcrumb"), Sense::click())
        .on_hover_cursor(CursorIcon::Text);
    response.widget_info(|| {
        let path = shell.breadcrumb.join(" / ");
        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("Path: {path}"))
    });
    let clicked = response.clicked();
    paint_breadcrumb(ui, bar, &shell.breadcrumb);
    (bar, clicked)
}

fn paint_breadcrumb(ui: &Ui, bar: Rect, segments: &[String]) {
    let cy = bar.center().y;
    let font = theme::mono_font(theme::PATH_FONT_SIZE);
    let painter = ui.painter();
    let mut x = bar.left() + theme::BAR_PADDING_X;
    for (i, segment) in segments.iter().enumerate() {
        if i > 0 {
            let sep = painter.text(
                pos2(x + 8.0, cy),
                Align2::LEFT_CENTER,
                "/",
                font.clone(),
                theme::with_opacity(theme::text(), 0.35),
            );
            x = sep.right() + 8.0;
        }
        let color = if i + 1 == segments.len() {
            theme::ember()
        } else {
            theme::text_dim()
        };
        x = painter
            .text(
                pos2(x, cy),
                Align2::LEFT_CENTER,
                segment,
                font.clone(),
                color,
            )
            .right();
    }
}

fn status_bar(ui: &mut Ui, status: &str, busy: bool) {
    let bar = ui.max_rect();
    let cy = bar.center().y;
    let font = theme::mono_font(theme::STATUS_FONT_SIZE);
    let painter = ui.painter();
    painter.text(
        pos2(bar.left() + theme::BAR_PADDING_X, cy),
        Align2::LEFT_CENTER,
        status,
        font.clone(),
        theme::text_dim(),
    );
    let (label, color) = if busy {
        (crate::i18n::tr("status.loading", "Loading"), theme::ember())
    } else {
        (crate::i18n::tr("status.ready", "Ready"), theme::success())
    };
    let state = painter.text(
        pos2(bar.right() - theme::BAR_PADDING_X, cy),
        Align2::RIGHT_CENTER,
        label,
        font,
        color,
    );
    painter.circle_filled(pos2(state.left() - 9.0, cy), 3.5, color);
}

// ---------------------------------------------------------------------------
// Resizing a frameless window
// ---------------------------------------------------------------------------

const RESIZE_MARGIN: f32 = 6.0;

fn resize_handles(ui: &mut Ui, window: Rect) {
    use ResizeDirection as D;
    let m = RESIZE_MARGIN;
    let (l, r, t, b) = (window.left(), window.right(), window.top(), window.bottom());
    let zones = [
        (
            D::North,
            Rect::from_min_max(pos2(l + m, t), pos2(r - m, t + m)),
        ),
        (
            D::South,
            Rect::from_min_max(pos2(l + m, b - m), pos2(r - m, b)),
        ),
        (
            D::West,
            Rect::from_min_max(pos2(l, t + m), pos2(l + m, b - m)),
        ),
        (
            D::East,
            Rect::from_min_max(pos2(r - m, t + m), pos2(r, b - m)),
        ),
        (
            D::NorthWest,
            Rect::from_min_max(pos2(l, t), pos2(l + m, t + m)),
        ),
        (
            D::NorthEast,
            Rect::from_min_max(pos2(r - m, t), pos2(r, t + m)),
        ),
        (
            D::SouthWest,
            Rect::from_min_max(pos2(l, b - m), pos2(l + m, b)),
        ),
        (
            D::SouthEast,
            Rect::from_min_max(pos2(r - m, b - m), pos2(r, b)),
        ),
    ];
    for (i, (dir, rect)) in zones.into_iter().enumerate() {
        let response = ui.interact(rect, Id::new(("ferrite_resize", i)), Sense::drag());
        if response.hovered() || response.dragged() {
            ui.ctx().set_cursor_icon(resize_cursor(dir));
        }
        if response.drag_started() {
            ui.ctx()
                .send_viewport_cmd(ViewportCommand::BeginResize(dir));
        }
    }
}

fn resize_cursor(dir: ResizeDirection) -> CursorIcon {
    use ResizeDirection as D;
    match dir {
        D::North | D::South => CursorIcon::ResizeVertical,
        D::East | D::West => CursorIcon::ResizeHorizontal,
        D::NorthWest | D::SouthEast => CursorIcon::ResizeNwSe,
        D::NorthEast | D::SouthWest => CursorIcon::ResizeNeSw,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Renders one frame headlessly to make sure the chrome lays out and
    /// paints without panicking (fonts, panels, interactions).
    #[test]
    fn renders_a_frame_headless() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx);
        let shell = Shell {
            tabs: vec!["src".into(), "docs".into()],
            active_tab: 0,
            breadcrumb: vec!["~".into(), "projects".into(), "ferrite".into()],
            mode: Mode::Visual,
            status: "3 items".into(),
            busy: true,
            path_extra: Some("main".into()),
            path_extra_dim: Some("↑1 vs origin/main".into()),
            ..Default::default()
        };
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1440.0, 900.0))),
            ..Default::default()
        };
        for _ in 0..2 {
            let output = ctx.run_ui(input.clone(), |ui| {
                let layout = begin(ui, &shell);
                assert!(layout.body.height() > 0.0);
                end(ui, &layout);
            });
            assert!(!output.shapes.is_empty());
        }
    }
}
