//! The single source of truth for Ferrite's look: colors, sizes, radii and fonts.
//!
//! Colors are never hardcoded anywhere else (CLAUDE.md section 6). Values come
//! from the design spec in CLAUDE.md section 4.

use egui::{Color32, CornerRadius, FontFamily, FontId, Shadow, Stroke, Visuals};

use crate::fonts;

/// Builds an opaque color from a `0xRRGGBB` literal.
const fn hex(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

/// Returns `color` with its alpha set to `opacity` (0.0..=1.0).
pub fn with_opacity(color: Color32, opacity: f32) -> Color32 {
    let alpha = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

// ---------------------------------------------------------------------------
// Color tokens (section 4, "Colors")
// ---------------------------------------------------------------------------

/// Area behind the window.
pub const BG_APP: Color32 = hex(0x140F0C);
/// Main window body, columns.
pub const PANEL: Color32 = hex(0x1C1714);
/// Title bar, tab strip, path bar.
pub const BAR: Color32 = hex(0x231C18);
/// Status bar.
pub const STATUS: Color32 = hex(0x211A16);
/// Preview pane, editors, rename buffer.
pub const SUNK: Color32 = hex(0x181310);
/// Command palette, search, popups.
pub const POPUP: Color32 = hex(0x2A221D);
/// Primary text.
pub const TEXT: Color32 = hex(0xEFE8DC);
/// Selected row background, palette highlight.
pub const SELECTION: Color32 = hex(0xB7410E);
/// Accent: logo, current path segment, hint labels, carets, focus rings.
pub const EMBER: Color32 = hex(0xE8743B);
/// Mode badge (NORMAL), filter chips, marks, terminal border.
pub const TEAL: Color32 = hex(0x2F6F73);
/// Folder icon.
pub const FOLDER: Color32 = hex(0xC9A15A);
/// File icon.
pub const FILE: Color32 = hex(0x7FA9A4);
/// "Ready", renamed, git branch, terminal prompt user.
pub const SUCCESS: Color32 = hex(0x8FD19E);
/// Search match highlight, code keywords.
pub const PEACH: Color32 = hex(0xF0915C);
/// `M` git badge.
pub const GIT_MODIFIED: Color32 = hex(0xD9A441);
/// Ignored files (also drawn at [`GIT_IGNORED_OPACITY`]).
pub const GIT_IGNORED: Color32 = hex(0x7A6E64);

/// Opacity of `text_dim` (the spec allows 60–75%).
pub const TEXT_DIM_OPACITY: f32 = 0.68;
/// Opacity applied to git-ignored entries.
pub const GIT_IGNORED_OPACITY: f32 = 0.45;
/// Opacity of the active tab's ember tint.
pub const ACTIVE_TAB_OPACITY: f32 = 0.22;
/// Size bars behind rows, normal mode.
pub const SIZE_BAR_OPACITY: f32 = 0.13;
/// Size bars behind rows, disk mode.
pub const SIZE_BAR_DISK_OPACITY: f32 = 0.38;

/// Fill of an inline size bar behind a row.
pub fn size_bar() -> Color32 {
    with_opacity(EMBER, SIZE_BAR_OPACITY)
}

/// Fill of a disk map block holding `share` of the folder: ember, stronger
/// for bigger blocks (13% up to 38%).
pub fn disk_block(share: f32) -> Color32 {
    let t = share.clamp(0.0, 1.0).sqrt();
    with_opacity(
        EMBER,
        SIZE_BAR_OPACITY + (SIZE_BAR_DISK_OPACITY - SIZE_BAR_OPACITY) * t,
    )
}
/// Divider lines: white at 6–8%.
pub const DIVIDER_OPACITY: f32 = 0.07;
/// Selection pill in a column that does not have focus (the parent column).
pub const INACTIVE_SELECTION_OPACITY: f32 = 0.35;
/// Row hover highlight.
pub const HOVER_OPACITY: f32 = 0.045;

/// Paths, sizes, hints.
pub fn text_dim() -> Color32 {
    with_opacity(TEXT, TEXT_DIM_OPACITY)
}

/// Background of a hovered row.
pub fn hover_fill() -> Color32 {
    with_opacity(TEXT, HOVER_OPACITY)
}

/// Rows inside the VISUAL range (other than the cursor row).
pub fn visual_range_fill() -> Color32 {
    with_opacity(SELECTION, 0.5)
}

/// Selection pill in an unfocused column.
pub fn inactive_selection() -> Color32 {
    with_opacity(SELECTION, INACTIVE_SELECTION_OPACITY)
}

/// 1 px divider stroke.
/// The 16 base terminal colors, tuned to sit on the warm-dark palette.
pub const ANSI: [Color32; 16] = [
    hex(0x3A302A),
    hex(0xD9614C),
    SUCCESS,
    GIT_MODIFIED,
    hex(0x6F9BC8),
    hex(0xC78BB0),
    hex(0x5FA8A8),
    hex(0xCFC6B8),
    GIT_IGNORED,
    EMBER,
    hex(0xA8E0B4),
    FOLDER,
    hex(0x9CC3E6),
    hex(0xE0A8CC),
    hex(0x8FD0CC),
    TEXT,
];

/// An indexed terminal color: the 16 above, the 6x6x6 cube, then grays.
pub fn ansi_color(i: u8) -> Color32 {
    match i {
        0..=15 => ANSI[i as usize],
        16..=231 => {
            let n = i - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            Color32::from_rgb(level(n / 36), level(n / 6 % 6), level(n % 6))
        }
        _ => {
            let v = 8 + (i - 232) * 10;
            Color32::from_rgb(v, v, v)
        }
    }
}

/// Code token colors, mapped onto the palette.
pub fn token_color(tok: ferrite_preview::Tok) -> Color32 {
    use ferrite_preview::Tok;
    match tok {
        Tok::Plain => TEXT,
        Tok::Comment => with_opacity(TEXT, 0.42),
        Tok::Keyword | Tok::Tag => PEACH,
        Tok::String => SUCCESS,
        Tok::Number => GIT_MODIFIED,
        Tok::Function | Tok::Heading => EMBER,
        Tok::Type => FILE,
        Tok::Attribute => FOLDER,
        Tok::Punctuation => with_opacity(TEXT, 0.6),
    }
}

pub fn divider() -> Stroke {
    Stroke::new(1.0, with_opacity(Color32::WHITE, DIVIDER_OPACITY))
}

// ---------------------------------------------------------------------------
// Layout metrics (section 4, "Layout")
// ---------------------------------------------------------------------------

pub const TITLE_BAR_HEIGHT: f32 = 58.0;
pub const PATH_BAR_HEIGHT: f32 = 54.0;
pub const STATUS_BAR_HEIGHT: f32 = 46.0;
pub const ROW_HEIGHT: f32 = 52.0;
pub const COLUMN_WIDTH: f32 = 310.0;
/// Horizontal padding inside the bars.
pub const BAR_PADDING_X: f32 = 18.0;
/// Inset of the selection pill inside a row.
pub const ROW_PILL_INSET_X: f32 = 8.0;
pub const ROW_PILL_INSET_Y: f32 = 3.0;
/// Narrowest a column may shrink to in a small window.
pub const MIN_COLUMN_WIDTH: f32 = 170.0;
/// Narrowest the preview pane may get before columns shrink.
/// Header above each pane when the window is split.
pub const PANE_HEADER_HEIGHT: f32 = 30.0;
/// Space between split panes.
pub const PANE_GAP: f32 = 6.0;
/// Share of the body the terminal panel takes.
pub const TERMINAL_SHARE: f32 = 0.36;
pub const MIN_PREVIEW_WIDTH: f32 = 260.0;
/// Command palette and pickers.
pub const PALETTE_WIDTH: f32 = 600.0;
pub const PALETTE_ROW_HEIGHT: f32 = 40.0;
/// Icon box size in rows.
pub const ROW_ICON_SIZE: f32 = 18.0;
pub const PREVIEW_PADDING: f32 = 22.0;
/// Line height of code/text in the preview pane.
pub const PREVIEW_LINE_HEIGHT: f32 = 20.0;

pub const WINDOW_RADIUS: u8 = 18;
pub const POPUP_RADIUS: u8 = 20;
pub const ROW_RADIUS: u8 = 8;
pub const CHIP_RADIUS: u8 = 10;

/// Side of the logo mark in the title bar.
pub const LOGO_SIZE: f32 = 26.0;
/// Height of the darker bottom edge on the logo mark.
pub const LOGO_EDGE: f32 = 3.0;

// ---------------------------------------------------------------------------
// Motion (section 4, "Motion")
// ---------------------------------------------------------------------------

/// Popups fade and scale in over this long.
pub const POPUP_ANIM_SECS: f32 = 0.14;
/// Popups start at 96% size.
pub const POPUP_START_SCALE: f32 = 0.96;

/// Cubic ease-out on 0..=1.
pub fn ease_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

// ---------------------------------------------------------------------------
// Type (section 4, "Type")
// ---------------------------------------------------------------------------

pub const ROW_FONT_SIZE: f32 = 15.5;
pub const TITLE_FONT_SIZE: f32 = 14.0;
pub const PATH_FONT_SIZE: f32 = 14.0;
pub const STATUS_FONT_SIZE: f32 = 13.0;
pub const BADGE_FONT_SIZE: f32 = 11.5;
pub const CODE_FONT_SIZE: f32 = 13.0;
pub const PREVIEW_TITLE_FONT_SIZE: f32 = 16.0;

/// Host Grotesk at the regular weight.
pub fn ui_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

/// Host Grotesk at the bold weight.
pub fn ui_bold_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(fonts::UI_BOLD.into()))
}

/// DM Mono, regular.
pub fn mono_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}

/// DM Mono, medium (badges, key hints).
pub fn mono_medium_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(fonts::MONO_MEDIUM.into()))
}

// ---------------------------------------------------------------------------
// Installing the theme
// ---------------------------------------------------------------------------

/// Installs fonts and visuals on the egui context. Call once at startup.
pub fn apply(ctx: &egui::Context) {
    fonts::install(ctx);
    ctx.set_visuals(visuals());
    ctx.global_style_mut(|style| {
        use egui::TextStyle;
        style.text_styles = [
            (TextStyle::Small, ui_font(12.0)),
            (TextStyle::Body, ui_font(ROW_FONT_SIZE)),
            (TextStyle::Button, ui_font(ROW_FONT_SIZE)),
            (TextStyle::Heading, ui_bold_font(20.0)),
            (TextStyle::Monospace, mono_font(PATH_FONT_SIZE)),
        ]
        .into();
    });
}

/// egui visuals derived from the color tokens.
pub fn visuals() -> Visuals {
    let mut v = Visuals::dark();
    v.override_text_color = Some(TEXT);
    v.weak_text_color = Some(text_dim());
    v.hyperlink_color = EMBER;
    v.panel_fill = PANEL;
    v.window_fill = POPUP;
    v.faint_bg_color = BAR;
    v.extreme_bg_color = SUNK;
    v.code_bg_color = SUNK;
    v.warn_fg_color = GIT_MODIFIED;
    v.error_fg_color = PEACH;
    v.window_corner_radius = CornerRadius::same(POPUP_RADIUS);
    v.menu_corner_radius = CornerRadius::same(POPUP_RADIUS);
    v.window_stroke = divider();
    v.window_shadow = popup_shadow();
    v.popup_shadow = popup_shadow();
    v.selection.bg_fill = SELECTION;
    v.selection.stroke = Stroke::new(1.0, TEXT);
    v.text_cursor.stroke = Stroke::new(2.0, EMBER);

    let w = &mut v.widgets;
    w.noninteractive.bg_stroke = divider();
    w.noninteractive.bg_fill = PANEL;
    w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    for (state, fill) in [
        (&mut w.inactive, BAR),
        (&mut w.hovered, POPUP),
        (&mut w.active, SELECTION),
        (&mut w.open, POPUP),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.corner_radius = CornerRadius::same(ROW_RADIUS);
        state.fg_stroke = Stroke::new(1.0, TEXT);
    }
    w.hovered.bg_stroke = Stroke::new(1.0, with_opacity(EMBER, 0.6));
    w.active.bg_stroke = Stroke::new(1.0, EMBER);
    v
}

/// Large soft shadow with a faint ember glow, for popups.
pub fn popup_shadow() -> Shadow {
    Shadow {
        offset: [0, 18],
        blur: 48,
        spread: 2,
        color: Color32::from_black_alpha(150),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(spec: &str) -> Color32 {
        let v = u32::from_str_radix(spec.trim_start_matches('#'), 16).unwrap();
        hex(v)
    }

    #[test]
    fn tokens_match_design_spec() {
        let spec = [
            (BG_APP, "#140F0C"),
            (PANEL, "#1C1714"),
            (BAR, "#231C18"),
            (STATUS, "#211A16"),
            (SUNK, "#181310"),
            (POPUP, "#2A221D"),
            (TEXT, "#EFE8DC"),
            (SELECTION, "#B7410E"),
            (EMBER, "#E8743B"),
            (TEAL, "#2F6F73"),
            (FOLDER, "#C9A15A"),
            (FILE, "#7FA9A4"),
            (SUCCESS, "#8FD19E"),
            (PEACH, "#F0915C"),
            (GIT_MODIFIED, "#D9A441"),
            (GIT_IGNORED, "#7A6E64"),
        ];
        for (token, hex_str) in spec {
            assert_eq!(token, parse(hex_str), "{hex_str}");
            assert_eq!(token.a(), 255);
        }
    }

    #[test]
    fn hex_splits_channels() {
        let c = hex(0x123456);
        assert_eq!((c.r(), c.g(), c.b(), c.a()), (0x12, 0x34, 0x56, 0xFF));
    }

    #[test]
    fn opacities_are_within_spec() {
        assert!((0.60..=0.75).contains(&TEXT_DIM_OPACITY));
        assert!((0.06..=0.08).contains(&DIVIDER_OPACITY));
        assert_eq!(text_dim().a(), (TEXT_DIM_OPACITY * 255.0).round() as u8);
        assert_eq!(with_opacity(EMBER, 2.0).a(), 255);
        assert_eq!(with_opacity(EMBER, -1.0).a(), 0);
    }
}
