//! Shared pieces of the list popups (search, jump) and list views: the query
//! box, keyboard navigation, and row painting.

use egui::text::LayoutJob;
use egui::{Context, Id, Key, Modifiers, Painter, Rect, TextEdit, TextFormat, Ui, pos2, vec2};

use crate::explorer::view::{paint_file, paint_folder, single_line};
use crate::theme;

/// Keys a list popup reacts to this frame.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Nav {
    pub close: bool,
    pub accept: bool,
    /// Net rows to move (down positive).
    pub delta: isize,
}

impl Nav {
    pub fn read(ctx: &Context) -> Self {
        ctx.input_mut(|i| {
            let down = i.count_and_consume_key(Modifiers::NONE, Key::ArrowDown)
                + i.count_and_consume_key(Modifiers::NONE, Key::Tab)
                + i.count_and_consume_key(Modifiers::CTRL, Key::N);
            let up = i.count_and_consume_key(Modifiers::NONE, Key::ArrowUp)
                + i.count_and_consume_key(Modifiers::CTRL, Key::P);
            Nav {
                close: i.consume_key(Modifiers::NONE, Key::Escape),
                accept: i.consume_key(Modifiers::NONE, Key::Enter),
                delta: down as isize - up as isize,
            }
        })
    }

    /// Applies `delta` to `selected` in a list of `len`, wrapping.
    pub fn moved(&self, selected: usize, len: usize) -> usize {
        if len == 0 {
            return 0;
        }
        (selected as isize + self.delta).rem_euclid(len as isize) as usize
    }
}

/// The popup's text field; returns true when the text changed.
pub fn query_box(ui: &mut Ui, id: Id, query: &mut String, placeholder: &str) -> bool {
    text_box(ui, id, query, placeholder, false)
}

/// Like [`query_box`], but shows dots.
pub fn secret_box(ui: &mut Ui, id: Id, secret: &mut String, placeholder: &str) -> bool {
    text_box(ui, id, secret, placeholder, true)
}

fn text_box(ui: &mut Ui, id: Id, text: &mut String, placeholder: &str, secret: bool) -> bool {
    let edit = TextEdit::singleline(text)
        .password(secret)
        .id(id)
        .hint_text(placeholder)
        .font(theme::ui_font(theme::ROW_FONT_SIZE + 1.0))
        .text_color(theme::text())
        .frame(egui::Frame::NONE)
        .margin(egui::Margin::symmetric(10, 10))
        .desired_width(f32::INFINITY)
        .show(ui);
    edit.response.response.request_focus();
    edit.response.response.changed()
}

/// Divider under the query box.
pub fn divider(ui: &mut Ui) {
    ui.painter().hline(
        ui.max_rect().x_range(),
        ui.cursor().top() + 4.0,
        theme::divider(),
    );
    ui.add_space(10.0);
}

/// Folder or file icon in a square at `left`, centered on `cy`.
pub fn icon(painter: &Painter, left: f32, cy: f32, is_dir: bool) {
    let size = theme::ROW_ICON_SIZE;
    let rect = Rect::from_min_size(pos2(left, cy - size / 2.0), vec2(size, size));
    if is_dir {
        paint_folder(painter, rect);
    } else {
        paint_file(painter, rect, theme::file());
    }
}

/// `text` with the characters at `matched` (sorted char indices) in peach,
/// cut with `…` to `max_width`.
/// On a selected (rust) row matches are underlined instead.
pub fn highlighted(
    text: &str,
    matched: &[u32],
    font: egui::FontId,
    max_width: f32,
    selected: bool,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    for (i, c) in text.chars().enumerate() {
        let hit = matched.binary_search(&(i as u32)).is_ok();
        let mut format = TextFormat::simple(font.clone(), theme::text());
        if hit && selected {
            format.underline = egui::Stroke::new(1.0, theme::text());
        } else if hit {
            format.color = theme::peach();
        }
        let mut buf = [0u8; 4];
        job.append(c.encode_utf8(&mut buf), 0.0, format);
    }
    job.wrap = single_line(String::new(), font, theme::text(), max_width).wrap;
    job
}

/// A dim one-line label cut to `max_width`.
pub fn dim_line(text: &str, font: egui::FontId, max_width: f32) -> LayoutJob {
    single_line(text.to_owned(), font, theme::text_dim(), max_width)
}

/// Filter chip in teal; returns its right edge.
pub fn chip(painter: &Painter, left: f32, cy: f32, label: &str) -> f32 {
    let galley = painter.layout_no_wrap(
        label.to_owned(),
        theme::mono_font(theme::STATUS_FONT_SIZE - 1.0),
        theme::text(),
    );
    let rect = Rect::from_min_size(pos2(left, cy - 11.0), vec2(galley.size().x + 16.0, 22.0));
    painter.rect_filled(rect, theme::CHIP_RADIUS, theme::teal());
    painter.galley(rect.center() - galley.size() / 2.0, galley, theme::text());
    rect.right()
}

/// `~`-shortened display of a path under `home`.
pub fn tilde(path: &str, home: Option<&std::path::Path>) -> String {
    let home = home.map(|h| h.to_string_lossy().into_owned());
    match home.as_deref().and_then(|h| path.strip_prefix(h)) {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => format!("~{rest}"),
        _ => path.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nav_wraps() {
        let nav = Nav {
            delta: -1,
            ..Default::default()
        };
        assert_eq!(nav.moved(0, 3), 2);
        let nav = Nav {
            delta: 4,
            ..Default::default()
        };
        assert_eq!(nav.moved(1, 3), 2);
        assert_eq!(nav.moved(5, 0), 0);
    }

    #[test]
    fn tilde_paths() {
        let home = std::path::Path::new("/home/me");
        assert_eq!(tilde("/home/me/src", Some(home)), "~/src");
        assert_eq!(tilde("/home/me", Some(home)), "~");
        assert_eq!(tilde("/home/meow", Some(home)), "/home/meow");
        assert_eq!(tilde("/etc", None), "/etc");
    }
}
