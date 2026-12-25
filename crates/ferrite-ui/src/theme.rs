//! The single source of truth for Ferrite's look: colors, sizes, radii and fonts.
//!
//! Colors are never hardcoded anywhere else (CLAUDE.md section 6). Values come
//! from the design spec in CLAUDE.md section 4.

use std::cell::Cell;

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

/// Declares the palette: a field, a default and an accessor per token.
macro_rules! palette {
    ($($(#[$doc:meta])* $name:ident = $hex:literal,)*) => {
        /// Every color token. Defaults are the design spec; `theme.toml`
        /// overrides them at runtime.
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub struct Palette {
            $($(#[$doc])* pub $name: Color32,)*
        }

        impl Palette {
            pub const DEFAULT: Palette = Palette { $($name: hex($hex),)* };
            /// Token names, as used in `theme.toml`.
            pub const NAMES: &[&str] = &[$(stringify!($name)),*];

            pub fn get(&self, name: &str) -> Option<Color32> {
                match name {
                    $(stringify!($name) => Some(self.$name),)*
                    _ => None,
                }
            }

            fn slot(&mut self, name: &str) -> Option<&mut Color32> {
                match name {
                    $(stringify!($name) => Some(&mut self.$name),)*
                    _ => None,
                }
            }
        }

        $($(#[$doc])* pub fn $name() -> Color32 {
            palette().$name
        })*
    };
}

palette! {
    /// Area behind the window.
    bg_app = 0x140F0C,
    /// Main window body, columns.
    panel = 0x1C1714,
    /// Title bar, tab strip, path bar.
    bar = 0x231C18,
    /// Status bar.
    status = 0x211A16,
    /// Preview pane, editors, rename buffer.
    sunk = 0x181310,
    /// Command palette, search, popups.
    popup = 0x2A221D,
    /// Primary text.
    text = 0xEFE8DC,
    /// Selected row background, palette highlight.
    selection = 0xB7410E,
    /// Accent: logo, current path segment, hint labels, carets, focus rings.
    ember = 0xE8743B,
    /// Mode badge (NORMAL), filter chips, marks, terminal border.
    teal = 0x2F6F73,
    /// Folder icon.
    folder = 0xC9A15A,
    /// File icon.
    file = 0x7FA9A4,
    /// "Ready", renamed, git branch, terminal prompt user.
    success = 0x8FD19E,
    /// Search match highlight, code keywords.
    peach = 0xF0915C,
    /// `M` git badge.
    git_modified = 0xD9A441,
    /// Ignored files (also drawn at `GIT_IGNORED_OPACITY`).
    git_ignored = 0x7A6E64,
    /// Disk map: pictures.
    map_images = 0x8FB573,
    /// Disk map: videos.
    map_video = 0xE8743B,
    /// Disk map: music and sound.
    map_audio = 0xC78BB0,
    /// Disk map: documents.
    map_documents = 0x6F9BC8,
    /// Disk map: archives and disk images.
    map_archives = 0xD9A441,
    /// Disk map: programs and libraries.
    map_programs = 0xC4553F,
    /// Disk map: source code.
    map_code = 0x4FA3A0,
    /// Disk map: every other file type.
    map_other = 0x8C7F73,
}

thread_local! {
    static PALETTE: Cell<Palette> = const { Cell::new(Palette::DEFAULT) };
}

/// The palette in use (on the UI thread).
pub fn palette() -> Palette {
    PALETTE.with(Cell::get)
}

/// Switches the palette (after `theme.toml` changed). Call
/// [`apply_visuals`] too so egui's own widgets follow.
pub fn set_palette(palette: Palette) {
    PALETTE.with(|p| p.set(palette));
}

#[derive(serde::Deserialize)]
struct ThemeFile {
    /// `"dark"` (the design), `"high-contrast"` or `"light"`.
    preset: Option<String>,
    #[serde(default)]
    colors: std::collections::BTreeMap<String, String>,
}

impl Palette {
    /// Black background, white text and brighter accents; every text color
    /// meets WCAG AA (4.5:1) against every background.
    pub const HIGH_CONTRAST: Palette = Palette {
        bg_app: hex(0x000000),
        panel: hex(0x000000),
        bar: hex(0x101010),
        status: hex(0x101010),
        sunk: hex(0x060606),
        popup: hex(0x161616),
        text: hex(0xFFFFFF),
        selection: hex(0x8A2C00),
        ember: hex(0xFF9A5C),
        teal: hex(0x155A5E),
        folder: hex(0xFFD27F),
        file: hex(0xA6E3DC),
        success: hex(0xA6F5B5),
        peach: hex(0xFFB07A),
        git_modified: hex(0xFFD060),
        git_ignored: hex(0xB4AAA0),
        // Disk map fills keep the design's colors.
        ..Palette::DEFAULT
    };

    /// Warm light theme in the same spirit as the dark design.
    pub const LIGHT: Palette = Palette {
        bg_app: hex(0xE6DFD5),
        panel: hex(0xF8F4EE),
        bar: hex(0xEFE8DE),
        status: hex(0xECE5DA),
        sunk: hex(0xFFFFFF),
        popup: hex(0xFFFFFF),
        text: hex(0x1E1814),
        selection: hex(0xF3C6AA),
        ember: hex(0x963B08),
        teal: hex(0xA6D6D8),
        folder: hex(0xA87420),
        file: hex(0x3C7A73),
        success: hex(0x236B32),
        peach: hex(0x9A4012),
        git_modified: hex(0x7A5400),
        git_ignored: hex(0x7A7068),
        ..Palette::DEFAULT
    };

    /// The palette a `preset` name stands for.
    pub fn preset(name: &str) -> Option<Palette> {
        match name.trim().to_ascii_lowercase().as_str() {
            "dark" | "default" => Some(Palette::DEFAULT),
            "high-contrast" | "high_contrast" | "contrast" => Some(Palette::HIGH_CONTRAST),
            "light" => Some(Palette::LIGHT),
            _ => None,
        }
    }

    /// Whether this is a light palette (dark text on light panels).
    pub fn is_light(&self) -> bool {
        luminance(self.panel) > 0.5
    }
}

/// WCAG relative luminance of an opaque color.
pub fn luminance(c: Color32) -> f32 {
    let lin = |v: u8| {
        let v = f32::from(v) / 255.0;
        if v <= 0.040_45 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
}

/// WCAG contrast ratio of `fg` (alpha blended over `bg`) against `bg`.
/// `bg` must be opaque.
pub fn contrast(fg: Color32, bg: Color32) -> f32 {
    let a = f32::from(fg.a()) / 255.0;
    // Color32 channels are premultiplied by alpha already.
    let mix = |f: u8, b: u8| (f32::from(f) + f32::from(b) * (1.0 - a)).round().min(255.0) as u8;
    let blended = Color32::from_rgb(
        mix(fg.r(), bg.r()),
        mix(fg.g(), bg.g()),
        mix(fg.b(), bg.b()),
    );
    let (x, y) = (luminance(blended), luminance(bg));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

thread_local! {
    static REDUCE_MOTION: Cell<bool> = const { Cell::new(false) };
}

/// Turns popup animations off (the OS asked for reduced motion).
pub fn set_reduce_motion(on: bool) {
    REDUCE_MOTION.with(|r| r.set(on));
}

pub fn reduce_motion() -> bool {
    REDUCE_MOTION.with(Cell::get)
}

/// A file tag: the key that toggles it (after `t`), its name and color.
#[derive(Clone, Debug, PartialEq)]
pub struct TagStyle {
    pub key: char,
    pub name: String,
    pub color: Color32,
}

/// Built-in tags, used when `theme.toml` has no `[tags]` table.
pub fn default_tags() -> Vec<TagStyle> {
    [
        ('i', "important", 0xE8743B),
        ('r', "review", 0xD9A441),
        ('d', "done", 0x8FD19E),
        ('w', "waiting", 0x5FA8AD),
    ]
    .into_iter()
    .map(|(key, name, rgb)| TagStyle {
        key,
        name: name.to_owned(),
        color: hex(rgb),
    })
    .collect()
}

thread_local! {
    static TAGS: std::cell::RefCell<Vec<TagStyle>> = std::cell::RefCell::new(default_tags());
}

/// The tags in use (on the UI thread).
pub fn tag_styles() -> Vec<TagStyle> {
    TAGS.with(|t| t.borrow().clone())
}

pub fn set_tag_styles(tags: Vec<TagStyle>) {
    TAGS.with(|t| *t.borrow_mut() = tags);
}

/// Color of the tag named `name`, if it is defined.
pub fn tag_color(name: &str) -> Option<Color32> {
    TAGS.with(|t| t.borrow().iter().find(|s| s.name == name).map(|s| s.color))
}

/// Reads `[tags]` from `theme.toml`: `key = ["name", "#RRGGBB"]`, one
/// letter or digit per tag (`x` is kept for "clear"). No table means the
/// defaults.
pub fn tags_from_toml(text: &str) -> (Vec<TagStyle>, Vec<String>) {
    #[derive(serde::Deserialize)]
    struct File {
        tags: Option<std::collections::BTreeMap<String, (String, String)>>,
    }
    let Ok(File { tags: Some(table) }) = toml::from_str::<File>(text) else {
        return (default_tags(), Vec::new());
    };
    let mut errors = Vec::new();
    let mut out = Vec::new();
    for (key, (name, color)) in table {
        let mut chars = key.chars();
        let (Some(k), None) = (chars.next(), chars.next()) else {
            errors.push(format!("tag key `{key}` must be one letter"));
            continue;
        };
        if !k.is_alphanumeric() || k == 'x' {
            errors.push(format!(
                "tag key `{key}` must be a letter or digit other than x"
            ));
            continue;
        }
        match parse_color(&color) {
            Some(color) => out.push(TagStyle {
                key: k,
                name: name.trim().to_owned(),
                color,
            }),
            None => errors.push(format!(
                "tag `{name}`: expected \"#RRGGBB\", got \"{color}\""
            )),
        }
    }
    (out, errors)
}

impl Palette {
    /// Reads `theme.toml`: the default palette with the colors it names
    /// replaced. Problems are returned alongside; good lines still apply.
    pub fn from_toml(text: &str) -> (Palette, Vec<String>) {
        let mut palette = Palette::DEFAULT;
        let file: ThemeFile = match toml::from_str(text) {
            Ok(file) => file,
            Err(err) => return (palette, vec![err.to_string()]),
        };
        let mut errors = Vec::new();
        if let Some(name) = &file.preset {
            match Palette::preset(name) {
                Some(p) => palette = p,
                None => errors.push(format!(
                    "unknown preset `{name}` (use \"dark\", \"high-contrast\" or \"light\")"
                )),
            }
        }
        for (name, value) in &file.colors {
            match (palette.slot(name), parse_color(value)) {
                (Some(slot), Some(color)) => *slot = color,
                (None, _) => errors.push(format!("unknown color `{name}`")),
                (Some(_), None) => {
                    errors.push(format!("`{name}`: expected \"#RRGGBB\", got \"{value}\""))
                }
            }
        }
        (palette, errors)
    }

    /// The default `theme.toml`, written on first run.
    pub fn default_toml() -> String {
        let mut out = String::from(
            "# Ferrite theme. Colors are \"#RRGGBB\"; saved changes apply at once.\n\
             # Delete a line to go back to its default.\n\
             # For the high-contrast or light theme, uncomment one preset line and\n\
             # delete the [colors] lines (any left override the preset):\n\
             # preset = \"high-contrast\"\n\
             # preset = \"light\"\n\n[colors]\n",
        );
        let d = Palette::DEFAULT;
        let mut tags = String::from(
            "\n# File tags: key = [\"name\", \"#RRGGBB\"]. Press t then the key to toggle a\n\
             # tag on the selection (t x clears); search with tag:name.\n[tags]\n",
        );
        for t in default_tags() {
            let c = t.color;
            tags.push_str(&format!(
                "{} = [\"{}\", \"#{:02X}{:02X}{:02X}\"]\n",
                t.key,
                t.name,
                c.r(),
                c.g(),
                c.b()
            ));
        }
        for name in Palette::NAMES {
            if let Some(c) = d.get(name) {
                out.push_str(&format!(
                    "{name} = \"#{:02X}{:02X}{:02X}\"\n",
                    c.r(),
                    c.g(),
                    c.b()
                ));
            }
        }
        out.push_str(&tags);
        out
    }
}

/// `"#RRGGBB"` (or without `#`) to an opaque color.
pub fn parse_color(text: &str) -> Option<Color32> {
    let hex_digits = text.trim().trim_start_matches('#');
    if hex_digits.len() != 6 {
        return None;
    }
    u32::from_str_radix(hex_digits, 16).ok().map(hex)
}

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
    with_opacity(ember(), SIZE_BAR_OPACITY)
}

/// Fill of a disk map block holding `share` of the folder: ember, stronger
/// for bigger blocks (13% up to 38%).
pub fn disk_block(share: f32) -> Color32 {
    let t = share.clamp(0.0, 1.0).sqrt();
    with_opacity(
        ember(),
        SIZE_BAR_OPACITY + (SIZE_BAR_DISK_OPACITY - SIZE_BAR_OPACITY) * t,
    )
}
/// Used-space bar of a drive: ember, rust red when over 90% full.
pub fn drive_fill(fill: f32) -> Color32 {
    if fill > 0.9 { selection() } else { ember() }
}

/// The empty track behind a drive's used-space bar.
pub fn drive_track() -> Color32 {
    with_opacity(text(), 0.08)
}

/// Color of a file category (`ferrite_index::sizes::category`) in the disk
/// map and its type list.
pub fn category_color(category: &str) -> Color32 {
    match category {
        "Images" => map_images(),
        "Video" => map_video(),
        "Audio" => map_audio(),
        "Documents" => map_documents(),
        "Archives" => map_archives(),
        "Programs" => map_programs(),
        "Code" => map_code(),
        _ => map_other(),
    }
}

/// Opposite corners of a disk map block: light at the top left, darker at
/// the bottom right, so neighbors stand apart (cushion shading).
pub fn cushion(color: Color32) -> (Color32, Color32) {
    let base = bg_app();
    (
        base.lerp_to_gamma(color, 0.78),
        base.lerp_to_gamma(color, 0.42),
    )
}

/// Many tiny items drawn as one block.
pub fn map_merged() -> Color32 {
    panel().lerp_to_gamma(text(), 0.12)
}

/// Space on a drive that could not be read.
pub fn map_locked() -> Color32 {
    panel().lerp_to_gamma(git_ignored(), 0.55)
}

/// Folder frames in the disk map, lighter the deeper they are.
pub fn map_folder(depth: u16) -> Color32 {
    panel().lerp_to_gamma(folder(), 0.10 + 0.04 * f32::from(depth.min(5)))
}
/// Divider lines: white at 6–8%.
pub const DIVIDER_OPACITY: f32 = 0.07;
/// Selection pill in a column that does not have focus (the parent column).
pub const INACTIVE_SELECTION_OPACITY: f32 = 0.35;
/// Row hover highlight.
pub const HOVER_OPACITY: f32 = 0.045;

/// Paths, sizes, hints.
pub fn text_dim() -> Color32 {
    with_opacity(text(), TEXT_DIM_OPACITY)
}

/// Background of a hovered row.
pub fn hover_fill() -> Color32 {
    with_opacity(text(), HOVER_OPACITY)
}

/// Rows inside the VISUAL range (other than the cursor row).
pub fn visual_range_fill() -> Color32 {
    with_opacity(selection(), 0.5)
}

/// Selection pill in an unfocused column.
pub fn inactive_selection() -> Color32 {
    with_opacity(selection(), INACTIVE_SELECTION_OPACITY)
}

/// 1 px divider stroke.
/// The 16 base terminal colors, tuned to sit on the warm-dark palette.
fn ansi_base() -> [Color32; 16] {
    [
        hex(0x3A302A),
        hex(0xD9614C),
        success(),
        git_modified(),
        hex(0x6F9BC8),
        hex(0xC78BB0),
        hex(0x5FA8A8),
        hex(0xCFC6B8),
        git_ignored(),
        ember(),
        hex(0xA8E0B4),
        folder(),
        hex(0x9CC3E6),
        hex(0xE0A8CC),
        hex(0x8FD0CC),
        text(),
    ]
}

/// An indexed terminal color: the 16 above, the 6x6x6 cube, then grays.
pub fn ansi_color(i: u8) -> Color32 {
    match i {
        0..=15 => ansi_base()[i as usize],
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
        Tok::Plain => text(),
        Tok::Comment => with_opacity(text(), 0.42),
        Tok::Keyword | Tok::Tag => peach(),
        Tok::String => success(),
        Tok::Number => git_modified(),
        Tok::Function | Tok::Heading => ember(),
        Tok::Type => file(),
        Tok::Attribute => folder(),
        Tok::Punctuation => with_opacity(text(), 0.6),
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
pub const COLUMN_WIDTH: f32 = ferrite_core::ui_state::DEFAULT_COLUMN_WIDTH;
/// Horizontal padding inside the bars.
pub const BAR_PADDING_X: f32 = 18.0;
/// Inset of the selection pill inside a row.
pub const ROW_PILL_INSET_X: f32 = 8.0;
pub const ROW_PILL_INSET_Y: f32 = 3.0;
/// Narrowest a column may shrink to in a small window.
pub const MIN_COLUMN_WIDTH: f32 = 170.0;
/// Widest a column may be dragged.
pub const MAX_COLUMN_WIDTH: f32 = 900.0;
/// Width of the grab area on a column divider.
pub const DIVIDER_GRAB: f32 = 8.0;
/// Narrowest the preview pane may get before columns shrink.
/// Header above each pane when the window is split.
pub const PANE_HEADER_HEIGHT: f32 = 30.0;
/// Space between split panes.
pub const PANE_GAP: f32 = 6.0;
/// The command bar (toolbar) under the path bar, and the room back,
/// forward and up take in the path bar while it is on.
pub const TOOLBAR_HEIGHT: f32 = 44.0;
pub const NAV_WIDTH: f32 = 104.0;
/// Column titles over the list view.
pub const LIST_HEADER_HEIGHT: f32 = 30.0;
/// Thumbnail grid: narrowest cell, cell height, the icon drawn for files
/// without a thumbnail, and the room under the picture for the name.
pub const GRID_CELL_MIN_WIDTH: f32 = 156.0;
pub const GRID_CELL_HEIGHT: f32 = 176.0;
pub const GRID_ICON_SIZE: f32 = 56.0;
pub const GRID_NAME_HEIGHT: f32 = 34.0;
/// Navigation sidebar (Ctrl+B).
pub const SIDEBAR_WIDTH: f32 = 230.0;
pub const SIDEBAR_ROW_HEIGHT: f32 = 34.0;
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
/// Detail columns (size, %, items, modified) in rows.
pub const DETAIL_FONT_SIZE: f32 = 12.5;
pub const SIDEBAR_FONT_SIZE: f32 = 14.0;
pub const TOOLBAR_FONT_SIZE: f32 = 13.5;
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
    apply_visuals(ctx);
    // Ctrl+= / Ctrl+- / Ctrl+0 are Ferrite actions (remembered zoom).
    ctx.options_mut(|o| o.zoom_with_keyboard = false);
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

/// Re-derives egui's visuals from the palette (after a theme reload).
pub fn apply_visuals(ctx: &egui::Context) {
    ctx.set_visuals(visuals());
}

/// egui visuals derived from the color tokens.
pub fn visuals() -> Visuals {
    let mut v = if palette().is_light() {
        Visuals::light()
    } else {
        Visuals::dark()
    };
    v.override_text_color = Some(text());
    v.weak_text_color = Some(text_dim());
    v.hyperlink_color = ember();
    v.panel_fill = panel();
    v.window_fill = popup();
    v.faint_bg_color = bar();
    v.extreme_bg_color = sunk();
    v.code_bg_color = sunk();
    v.warn_fg_color = git_modified();
    v.error_fg_color = peach();
    v.window_corner_radius = CornerRadius::same(POPUP_RADIUS);
    v.menu_corner_radius = CornerRadius::same(POPUP_RADIUS);
    v.window_stroke = divider();
    v.window_shadow = popup_shadow();
    v.popup_shadow = popup_shadow();
    v.selection.bg_fill = selection();
    v.selection.stroke = Stroke::new(1.0, text());
    v.text_cursor.stroke = Stroke::new(2.0, ember());

    let w = &mut v.widgets;
    w.noninteractive.bg_stroke = divider();
    w.noninteractive.bg_fill = panel();
    w.noninteractive.fg_stroke = Stroke::new(1.0, text());
    for (state, fill) in [
        (&mut w.inactive, bar()),
        (&mut w.hovered, popup()),
        (&mut w.active, selection()),
        (&mut w.open, popup()),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.corner_radius = CornerRadius::same(ROW_RADIUS);
        state.fg_stroke = Stroke::new(1.0, text());
    }
    w.hovered.bg_stroke = Stroke::new(1.0, with_opacity(ember(), 0.6));
    w.active.bg_stroke = Stroke::new(1.0, ember());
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

/// Accent colors Settings offers besides the theme's own.
pub const ACCENTS: &[(&str, Color32)] = &[
    ("Gold", hex(0xD9A441)),
    ("Green", hex(0x6FB07F)),
    ("Teal", hex(0x4FA3A5)),
    ("Blue", hex(0x5B9BD5)),
    ("Purple", hex(0xA77BCA)),
    ("Pink", hex(0xD9748F)),
];

/// `color` the way `theme.toml` writes it.
pub fn to_hex(color: Color32) -> String {
    format!("#{:02X}{:02X}{:02X}", color.r(), color.g(), color.b())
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
            (bg_app(), "#140F0C"),
            (panel(), "#1C1714"),
            (bar(), "#231C18"),
            (status(), "#211A16"),
            (sunk(), "#181310"),
            (popup(), "#2A221D"),
            (text(), "#EFE8DC"),
            (selection(), "#B7410E"),
            (ember(), "#E8743B"),
            (teal(), "#2F6F73"),
            (folder(), "#C9A15A"),
            (file(), "#7FA9A4"),
            (success(), "#8FD19E"),
            (peach(), "#F0915C"),
            (git_modified(), "#D9A441"),
            (git_ignored(), "#7A6E64"),
        ];
        for (token, hex_str) in spec {
            assert_eq!(token, parse(hex_str), "{hex_str}");
            assert_eq!(token.a(), 255);
        }
    }

    #[test]
    fn theme_toml_overrides_colors() {
        let (p, errors) = Palette::from_toml(
            "[colors]\nember = \"#112233\"\nteal = \"blue\"\nshiny = \"#000000\"\n",
        );
        assert_eq!(p.ember, hex(0x112233));
        assert_eq!(p.teal, Palette::DEFAULT.teal);
        assert_eq!(errors.len(), 2, "{errors:?}");
        let (p, errors) = Palette::from_toml(&Palette::default_toml());
        assert!(errors.is_empty());
        assert_eq!(p, Palette::DEFAULT);
        set_palette(Palette::from_toml("[colors]\ntext = \"#FFFFFF\"").0);
        assert_eq!(text(), Color32::WHITE);
        set_palette(Palette::DEFAULT);
    }

    #[test]
    fn accessible_presets_meet_wcag_aa() {
        for (name, p, body_min) in [
            ("high-contrast", Palette::HIGH_CONTRAST, 7.0),
            ("light", Palette::LIGHT, 4.5),
        ] {
            let backgrounds = [p.panel, p.bar, p.status, p.sunk, p.popup];
            let dim = with_opacity(p.text, TEXT_DIM_OPACITY);
            for bg in backgrounds {
                assert!(contrast(p.text, bg) >= body_min, "{name}: text");
                assert!(contrast(dim, bg) >= 4.5, "{name}: dim text {bg:?}");
                for (token, c) in [
                    ("ember", p.ember),
                    ("success", p.success),
                    ("peach", p.peach),
                    ("git_modified", p.git_modified),
                ] {
                    let ratio = contrast(c, bg);
                    assert!(ratio >= 4.5, "{name}: {token} on {bg:?} is {ratio:.2}");
                }
            }
            // Text drawn on the selection pill and on the teal badge.
            assert!(contrast(p.text, p.selection) >= 4.5, "{name}: selection");
            assert!(contrast(p.text, p.teal) >= 4.5, "{name}: teal badge");
        }
        assert!(Palette::LIGHT.is_light() && !Palette::HIGH_CONTRAST.is_light());
    }

    #[test]
    fn presets_come_from_theme_toml() {
        let (p, errors) = Palette::from_toml("preset = \"light\"\n");
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(p, Palette::LIGHT);
        let (p, _) =
            Palette::from_toml("preset = \"high-contrast\"\n[colors]\nember = \"#112233\"\n");
        assert_eq!(p.text, Palette::HIGH_CONTRAST.text);
        assert_eq!(p.ember, hex(0x112233));
        let (p, errors) = Palette::from_toml("preset = \"neon\"\n");
        assert_eq!((p, errors.len()), (Palette::DEFAULT, 1));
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
        assert_eq!(with_opacity(ember(), 2.0).a(), 255);
        assert_eq!(with_opacity(ember(), -1.0).a(), 0);
    }

    #[test]
    fn tags_come_from_theme_toml() {
        let (tags, errors) = tags_from_toml(&Palette::default_toml());
        assert!(errors.is_empty(), "{errors:?}");
        let by_key = |mut t: Vec<TagStyle>| {
            t.sort_by_key(|s| s.key);
            t
        };
        assert_eq!(by_key(tags), by_key(default_tags()));
        let (palette, errors) = Palette::from_toml(&Palette::default_toml());
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(palette.ember, Palette::DEFAULT.ember);

        let (tags, errors) = tags_from_toml(
            "[tags]\nu = [\"urgent\", \"#FF0000\"]\nx = [\"no\", \"#000000\"]\nab = [\"no\", \"#000000\"]\nq = [\"bad\", \"red\"]\n",
        );
        assert_eq!(errors.len(), 3, "{errors:?}");
        assert_eq!(tags.len(), 1);
        assert_eq!((tags[0].key, tags[0].name.as_str()), ('u', "urgent"));
        assert_eq!(tags_from_toml("[colors]\n").0, default_tags());
    }
}
