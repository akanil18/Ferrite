//! The command bar for mouse users (off by default; "Toggle toolbar"): New,
//! Cut, Copy, Paste, Rename, Delete | Sort, View, Filter | more. Each button
//! runs an [`Action`] and its tooltip shows the action's name and shortcut.
//! Back, forward and up buttons are drawn in the path bar while it is on.

use egui::{Align2, Id, Popup, PopupCloseBehavior, Rect, Response, Sense, Stroke, Ui, pos2, vec2};

use crate::actions::Action;
use crate::keymap::Keymap;
use crate::theme;

const BUTTON_HEIGHT: f32 = 30.0;
const PAD_X: f32 = 11.0;
const GAP: f32 = 4.0;

/// Which view switches are on, for the View menu's check marks.
#[derive(Clone, Copy, Debug, Default)]
pub struct ViewState {
    pub hidden: bool,
    pub extensions: bool,
    pub system: bool,
    pub details: bool,
    pub size_bars: bool,
    pub preview: bool,
    pub sidebar: bool,
    pub terminal: bool,
}

/// One button: label, action, and whether it opens a menu.
const LEFT: &[(&str, Action, bool)] = &[
    ("New", Action::NewItem, true),
    ("Cut", Action::Cut, false),
    ("Copy", Action::Copy, false),
    ("Paste", Action::Paste, false),
    ("Rename", Action::Rename, false),
    ("Delete", Action::Trash, false),
];

const MIDDLE: &[(&str, Action, bool)] = &[
    ("Sort", Action::SortMenu, true),
    ("Filter", Action::Filter, false),
];

/// The View menu's rows: label, action, and its switch.
fn view_rows(v: &ViewState) -> [(&'static str, Action, Option<bool>); 10] {
    [
        ("Hidden files", Action::ToggleHidden, Some(v.hidden)),
        (
            "File extensions",
            Action::ToggleExtensions,
            Some(v.extensions),
        ),
        (
            "Protected system files",
            Action::ToggleSystemFiles,
            Some(v.system),
        ),
        ("Detail columns", Action::ToggleDetails, Some(v.details)),
        ("Size bars", Action::ToggleSizeBars, Some(v.size_bars)),
        ("Preview pane", Action::TogglePreview, Some(v.preview)),
        ("Sidebar", Action::ToggleSidebar, Some(v.sidebar)),
        ("Terminal", Action::ToggleTerminal, Some(v.terminal)),
        ("Disk map", Action::DiskMap, None),
        ("Timeline", Action::Timeline, None),
    ]
}

/// Draws the command bar in `rect`; returns the action of a clicked button.
pub fn show(ui: &mut Ui, rect: Rect, keymap: &Keymap, view: &ViewState) -> Option<Action> {
    ui.painter().rect_filled(rect, 0.0, theme::bar());
    ui.painter()
        .hline(rect.x_range(), rect.bottom() - 0.5, theme::divider());
    let cy = rect.center().y;
    let mut x = rect.left() + theme::BAR_PADDING_X - 6.0;
    let mut chosen = None;
    for &(label, action, menu) in LEFT {
        let (_, clicked) = button(ui, &mut x, cy, label, menu, tip(keymap, action));
        if clicked && action.available() {
            chosen = Some(action);
        }
    }
    separator(ui, &mut x, rect);
    for &(label, action, menu) in MIDDLE.iter().take(1) {
        if button(ui, &mut x, cy, label, menu, tip(keymap, action)).1 {
            chosen = Some(action);
        }
    }
    let (view_button, _) = button(
        ui,
        &mut x,
        cy,
        "View",
        true,
        "Show or hide parts of the view".into(),
    );
    if let Some(action) = view_menu(&view_button, keymap, view) {
        chosen = Some(action);
    }
    for &(label, action, menu) in MIDDLE.iter().skip(1) {
        if button(ui, &mut x, cy, label, menu, tip(keymap, action)).1 {
            chosen = Some(action);
        }
    }
    let mut right = rect.right() - theme::BAR_PADDING_X - 62.0;
    let more = tip(keymap, Action::CommandPalette);
    if button(ui, &mut right, cy, "More", false, more).1 {
        chosen = Some(Action::CommandPalette);
    }
    chosen
}

/// "Title · Shortcut" for a tooltip.
fn tip(keymap: &Keymap, action: Action) -> String {
    match keymap.shortcut(action) {
        Some(chord) => format!("{} · {}", action.title(), chord.label()),
        None => action.title().to_owned(),
    }
}

/// A text button at `x` (advanced past it). Returns its response and
/// whether it was clicked.
fn button(
    ui: &mut Ui,
    x: &mut f32,
    cy: f32,
    label: &'static str,
    menu: bool,
    tip: String,
) -> (Response, bool) {
    let id_label = label;
    let label = crate::i18n::tr(&format!("toolbar.{}", label.to_ascii_lowercase()), label);
    let font = theme::ui_font(theme::TOOLBAR_FONT_SIZE);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font, theme::text());
    let chevron = if menu { 14.0 } else { 0.0 };
    let width = galley.size().x + 2.0 * PAD_X + chevron;
    let rect = Rect::from_min_size(
        pos2(*x, cy - BUTTON_HEIGHT / 2.0),
        vec2(width, BUTTON_HEIGHT),
    );
    *x = rect.right() + GAP;
    let response = ui
        .interact(rect, Id::new(("ferrite_toolbar", id_label)), Sense::click())
        .on_hover_text(tip);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
    let painter = ui.painter();
    if response.hovered() {
        painter.rect_filled(rect, theme::ROW_RADIUS, theme::hover_fill());
    }
    if response.has_focus() {
        painter.rect_stroke(
            rect,
            theme::ROW_RADIUS,
            Stroke::new(1.5, theme::ember()),
            egui::StrokeKind::Inside,
        );
    }
    let color = if response.hovered() {
        theme::text()
    } else {
        theme::with_opacity(theme::text(), 0.82)
    };
    painter.galley(
        pos2(rect.left() + PAD_X, cy - galley.size().y / 2.0),
        galley,
        color,
    );
    if menu {
        let c = pos2(rect.right() - PAD_X - 4.0, cy + 1.0);
        painter.line(
            vec![
                pos2(c.x - 3.5, c.y - 2.0),
                c + vec2(0.0, 2.0),
                pos2(c.x + 3.5, c.y - 2.0),
            ],
            Stroke::new(1.3, theme::text_dim()),
        );
    }
    let clicked = response.clicked();
    (response, clicked)
}

fn separator(ui: &Ui, x: &mut f32, rect: Rect) {
    let sx = *x + 4.0;
    ui.painter().vline(
        sx,
        rect.y_range().shrink(12.0),
        Stroke::new(1.0, theme::with_opacity(theme::text(), 0.1)),
    );
    *x = sx + 4.0 + GAP;
}

/// The View dropdown under `button`.
fn view_menu(button: &Response, keymap: &Keymap, view: &ViewState) -> Option<Action> {
    let mut chosen = None;
    Popup::menu(button)
        .close_behavior(PopupCloseBehavior::CloseOnClick)
        .width(250.0)
        .show(|ui| {
            for (label, action, on) in view_rows(view) {
                if !action.available() {
                    continue;
                }
                if menu_row(ui, label, on, keymap.shortcut(action).map(|c| c.label())) {
                    chosen = Some(action);
                }
            }
        });
    chosen
}

fn menu_row(ui: &mut Ui, label: &str, on: Option<bool>, keys: Option<String>) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::click());
    let painter = ui.painter();
    if response.hovered() {
        painter.rect_filled(rect, theme::ROW_RADIUS, theme::selection());
    }
    let cy = rect.center().y;
    if on == Some(true) {
        let c = pos2(rect.left() + 14.0, cy);
        painter.line(
            vec![
                c + vec2(-4.0, 0.0),
                c + vec2(-1.0, 3.5),
                c + vec2(5.0, -4.0),
            ],
            Stroke::new(1.6, theme::ember()),
        );
    }
    painter.text(
        pos2(rect.left() + 28.0, cy),
        Align2::LEFT_CENTER,
        label,
        theme::ui_font(theme::TOOLBAR_FONT_SIZE),
        theme::text(),
    );
    if let Some(keys) = keys {
        painter.text(
            pos2(rect.right() - 8.0, cy),
            Align2::RIGHT_CENTER,
            keys,
            theme::mono_font(theme::BADGE_FONT_SIZE),
            theme::text_dim(),
        );
    }
    response.clicked()
}

/// Back, forward and up in the path bar, from `left`. Returns the space
/// they take and the action of a clicked one.
pub fn nav_buttons(ui: &Ui, left: f32, cy: f32, keymap: &Keymap) -> (f32, Option<Action>) {
    let mut chosen = None;
    let size = 30.0;
    let mut x = left;
    for (i, action) in [Action::Back, Action::Forward, Action::Parent]
        .into_iter()
        .enumerate()
    {
        let rect = Rect::from_center_size(pos2(x + size / 2.0, cy), vec2(size, size));
        x += size + 2.0;
        let response = ui
            .interact(rect, Id::new(("ferrite_nav", i)), Sense::click())
            .on_hover_text(tip(keymap, action));
        let painter = ui.painter();
        if response.hovered() {
            painter.rect_filled(rect, theme::ROW_RADIUS, theme::hover_fill());
        }
        let color = if response.hovered() {
            theme::text()
        } else {
            theme::text_dim()
        };
        let c = rect.center();
        let stroke = Stroke::new(1.6, color);
        let points = match i {
            0 => vec![c + vec2(2.5, -5.0), c + vec2(-2.5, 0.0), c + vec2(2.5, 5.0)],
            1 => vec![
                c + vec2(-2.5, -5.0),
                c + vec2(2.5, 0.0),
                c + vec2(-2.5, 5.0),
            ],
            _ => {
                painter.line_segment([c + vec2(0.0, -5.5), c + vec2(0.0, 5.5)], stroke);
                vec![
                    c + vec2(-4.5, -1.0),
                    c + vec2(0.0, -5.5),
                    c + vec2(4.5, -1.0),
                ]
            }
        };
        painter.line(points, stroke);
        if response.clicked() {
            chosen = Some(action);
        }
    }
    (x - left + 6.0, chosen)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_menu_marks_what_is_on() {
        let state = ViewState {
            hidden: true,
            ..ViewState::default()
        };
        let rows = view_rows(&state);
        assert_eq!(rows[0].2, Some(true));
        assert_eq!(rows[1].2, Some(false));
        assert!(rows.iter().all(|(_, a, _)| Action::ALL.contains(a)));
    }
}
