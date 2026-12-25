//! The preview pane: a header (icon, name, details) and a body for each kind
//! of preview: text, highlighted code, Markdown, images, archives.

use egui::text::{LayoutJob, TextFormat};
use egui::{
    Align2, ColorImage, Rect, ScrollArea, Sense, TextureOptions, Ui, UiBuilder, Vec2, pos2, vec2,
};
use ferrite_core::format::{format_count, format_size};
use ferrite_preview::archive::ArchivePreview;
use ferrite_preview::markdown::{Block, Run};
use ferrite_preview::{ImagePreview, Preview, Span};

use super::view::{paint_file, paint_folder, paint_icon, single_line};
use super::{Column, ColumnStatus, Explorer, FilePreview};
use crate::theme;

const PREVIEW_ICON: f32 = 30.0;
const PREVIEW_HEADER: f32 = 64.0;

pub fn show(ui: &mut Ui, rect: Rect, ex: &mut Explorer) {
    ui.painter().rect_filled(rect, 0, theme::sunk());
    let Some(entry) = ex.current.selected_entry().cloned() else {
        return;
    };
    let inner = rect.shrink(theme::PREVIEW_PADDING);
    if inner.width() <= 0.0 || inner.height() <= 0.0 {
        return;
    }
    let file = ex.preview.as_mut().filter(|p| p.entry.name == entry.name);
    let subtitle = if entry.is_dir() {
        folder_summary(&ex.child)
    } else {
        file_summary(entry.size, file.as_ref().and_then(|f| f.content.as_deref()))
    };
    let header = Rect::from_min_size(inner.min, vec2(inner.width(), PREVIEW_HEADER));
    let path = ex.current.dir.as_ref().map(|d| d.join(&entry.name));
    preview_header(ui, header, &entry, path.as_deref(), &subtitle);

    if let Some(file) = file {
        let body = Rect::from_min_max(pos2(inner.left(), header.bottom() + BODY_GAP), inner.max);
        file_body(ui, body, file);
        // Scrolled content slides under the header line and fades out
        // there, instead of being cut in the middle of the gap.
        fade_down(
            ui.painter(),
            Rect::from_min_max(
                pos2(inner.left(), header.bottom() + 1.0),
                pos2(inner.right(), header.bottom() + BODY_GAP),
            ),
            theme::sunk(),
        );
    }
}

fn folder_summary(child: &Column) -> String {
    match &child.status {
        ColumnStatus::Unused | ColumnStatus::Loading => "Folder · loading…".to_owned(),
        ColumnStatus::Streaming => format!(
            "Folder · {} so far",
            format_count(child.entries.len(), "item", "items")
        ),
        ColumnStatus::Ready => format!(
            "Folder · {}",
            format_count(child.entries.len(), "item", "items")
        ),
        ColumnStatus::Failed(err) => format!("Can't open: {err}"),
    }
}

/// Size, plus what the preview knows (resolution, language, entries).
fn file_summary(size: u64, preview: Option<&Preview>) -> String {
    let size = format_size(size);
    match preview {
        Some(Preview::Image(img)) => {
            format!("{} · {} × {} · {size}", img.label, img.width, img.height)
        }
        Some(Preview::Code {
            language, lines, ..
        }) => {
            format!(
                "{language} · {} · {size}",
                format_count(lines.len(), "line", "lines")
            )
        }
        Some(Preview::Markdown { .. }) => format!("Markdown · {size}"),
        Some(Preview::Archive(a)) => format!(
            "{} · {} · {} unpacked",
            a.format.label(),
            format_count(a.total_entries, "entry", "entries"),
            format_size(a.total_size)
        ),
        _ => size,
    }
}

fn preview_header(
    ui: &Ui,
    rect: Rect,
    entry: &ferrite_core::entry::Entry,
    path: Option<&std::path::Path>,
    subtitle: &str,
) {
    let painter = ui.painter();
    let icon = Rect::from_min_size(
        pos2(rect.left(), rect.top() + 4.0),
        Vec2::splat(PREVIEW_ICON),
    );
    paint_icon(painter, icon, entry, path);
    let text_left = icon.right() + 14.0;
    let width = rect.right() - text_left;
    let title = painter.layout_job(single_line(
        entry.name.clone(),
        theme::ui_bold_font(theme::PREVIEW_TITLE_FONT_SIZE),
        theme::text(),
        width,
    ));
    painter.galley(pos2(text_left, rect.top()), title, theme::text());
    let sub = painter.layout_job(single_line(
        subtitle.to_owned(),
        theme::mono_font(theme::STATUS_FONT_SIZE),
        theme::text_dim(),
        width,
    ));
    painter.galley(pos2(text_left, rect.top() + 24.0), sub, theme::text_dim());
    painter.hline(rect.x_range(), rect.bottom(), theme::divider());
}

fn file_body(ui: &mut Ui, rect: Rect, file: &mut FilePreview) {
    let Some(content) = file.content.clone() else {
        return;
    };
    let id = egui::Id::new(("ferrite_preview", file.opened));
    let message = match content.as_ref() {
        Preview::Empty => "Empty file",
        Preview::Binary => "Binary file · no text preview",
        Preview::Failed(err) | Preview::Unavailable(err) => err.as_str(),
        Preview::Text { lines, truncated } => {
            let rows: Vec<Line> = lines.iter().map(|l| Line::Plain(l)).collect();
            return code_lines(ui, rect, id, &rows, *truncated);
        }
        Preview::Code {
            lines, truncated, ..
        } => {
            let rows: Vec<Line> = lines.iter().map(|l| Line::Spans(l)).collect();
            return code_lines(ui, rect, id, &rows, *truncated);
        }
        Preview::Markdown { blocks, truncated } => {
            return markdown(ui, rect, id, blocks, *truncated);
        }
        Preview::Image(img) => return image(ui, rect, img, &mut file.texture),
        Preview::Archive(a) => return archive(ui, rect, id, a),
    };
    let galley = ui.painter().layout(
        message.to_owned(),
        theme::ui_font(theme::STATUS_FONT_SIZE),
        theme::text_dim(),
        rect.width(),
    );
    ui.painter()
        .galley(rect.left_top(), galley, theme::text_dim());
}

/// A child ui clipped to `rect`, for scroll areas.
/// Space between the header line and the preview body.
const BODY_GAP: f32 = 14.0;

/// A band that goes from `color` at the top to transparent at the bottom.
fn fade_down(painter: &egui::Painter, rect: Rect, color: egui::Color32) {
    let mut mesh = egui::Mesh::default();
    let clear = egui::Color32::TRANSPARENT;
    mesh.colored_vertex(rect.left_top(), color);
    mesh.colored_vertex(rect.right_top(), color);
    mesh.colored_vertex(rect.right_bottom(), clear);
    mesh.colored_vertex(rect.left_bottom(), clear);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(egui::Shape::mesh(mesh));
}

fn child(ui: &mut Ui, rect: Rect) -> Ui {
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect));
    // Content may scroll up to the header line (the gap above the body).
    let clip = Rect::from_min_max(pos2(rect.left(), rect.top() - BODY_GAP + 1.0), rect.max);
    child.set_clip_rect(clip.intersect(ui.clip_rect()));
    child.spacing_mut().item_spacing = Vec2::ZERO;
    child
}

fn truncated_note(ui: &Ui, rect: Rect) {
    ui.painter().text(
        pos2(rect.left(), rect.bottom()),
        Align2::LEFT_BOTTOM,
        "Preview shows the start of the file",
        theme::ui_font(theme::STATUS_FONT_SIZE),
        theme::text_dim(),
    );
}

// -- Text and code -----------------------------------------------------------

enum Line<'a> {
    Plain(&'a str),
    Spans(&'a [Span]),
}

/// Virtualized lines with a line-number gutter; code spans are colored.
fn code_lines(ui: &mut Ui, rect: Rect, id: egui::Id, lines: &[Line], truncated: bool) {
    let footer = if truncated {
        theme::PREVIEW_LINE_HEIGHT + 8.0
    } else {
        0.0
    };
    let area = Rect::from_min_max(rect.min, pos2(rect.right(), rect.bottom() - footer));
    let mut area_ui = child(ui, area);
    let font = theme::mono_font(theme::CODE_FONT_SIZE);
    let digits = lines.len().max(1).ilog10() as usize + 1;
    let gutter = ui
        .painter()
        .layout_no_wrap("0".repeat(digits), font.clone(), theme::text())
        .size()
        .x
        + 16.0;
    let number_color = theme::with_opacity(theme::text(), 0.3);

    ScrollArea::both().id_salt(id).auto_shrink(false).show_rows(
        &mut area_ui,
        theme::PREVIEW_LINE_HEIGHT,
        lines.len(),
        |ui, rows| {
            for i in rows {
                let job = match &lines[i] {
                    Line::Plain(text) => LayoutJob::simple_singleline(
                        (*text).to_owned(),
                        font.clone(),
                        theme::text(),
                    ),
                    Line::Spans(spans) => {
                        let mut job = LayoutJob::default();
                        for span in *spans {
                            job.append(
                                &span.text,
                                0.0,
                                TextFormat::simple(font.clone(), theme::token_color(span.tok)),
                            );
                        }
                        job
                    }
                };
                let galley = ui.painter().layout_job(job);
                let width = (gutter + galley.size().x).max(ui.available_width());
                let (row, _) =
                    ui.allocate_exact_size(vec2(width, theme::PREVIEW_LINE_HEIGHT), Sense::hover());
                let y = row.center().y;
                ui.painter().text(
                    pos2(row.left() + gutter - 16.0, y),
                    Align2::RIGHT_CENTER,
                    i + 1,
                    font.clone(),
                    number_color,
                );
                ui.painter().galley(
                    pos2(row.left() + gutter, y - galley.size().y / 2.0),
                    galley,
                    theme::text(),
                );
            }
        },
    );
    if truncated {
        truncated_note(ui, rect);
    }
}

// -- Markdown ----------------------------------------------------------------

fn runs_job(runs: &[Run], size: f32, bold: bool, color: egui::Color32, width: f32) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.wrap.max_width = width;
    for run in runs {
        let font = if run.style.code {
            theme::mono_font(size - 1.0)
        } else if bold || run.style.bold {
            theme::ui_bold_font(size)
        } else {
            theme::ui_font(size)
        };
        let mut format = TextFormat::simple(
            font,
            if run.style.link {
                theme::ember()
            } else {
                color
            },
        );
        format.italics = run.style.italic || run.style.math;
        if run.style.math {
            format.color = theme::text();
        }
        if run.style.code {
            format.background = theme::with_opacity(theme::text(), 0.07);
            format.color = theme::peach();
        }
        if run.style.strike {
            format.strikethrough = egui::Stroke::new(1.0, color);
        }
        if run.style.link {
            format.underline = egui::Stroke::new(1.0, theme::with_opacity(theme::ember(), 0.6));
        }
        job.append(&run.text, 0.0, format);
    }
    job
}

fn markdown(ui: &mut Ui, rect: Rect, id: egui::Id, blocks: &[Block], truncated: bool) {
    let mut area_ui = child(ui, rect);
    let width = rect.width() - 12.0;
    let body = theme::ROW_FONT_SIZE - 1.5;
    ScrollArea::vertical()
        .id_salt(id)
        .auto_shrink(false)
        .show(&mut area_ui, |ui| {
            ui.set_width(width);
            for block in blocks {
                match block {
                    Block::Heading { level, runs } => {
                        let size = match level {
                            1 => 24.0,
                            2 => 20.0,
                            3 => 17.0,
                            _ => body + 1.0,
                        };
                        ui.add_space(if *level <= 2 { 14.0 } else { 10.0 });
                        let color = if *level == 1 {
                            theme::ember()
                        } else {
                            theme::text()
                        };
                        ui.label(runs_job(runs, size, true, color, width));
                        if *level <= 2 {
                            ui.add_space(4.0);
                            let y = ui.cursor().top();
                            ui.painter()
                                .hline(ui.max_rect().x_range(), y, theme::divider());
                        }
                        ui.add_space(6.0);
                    }
                    Block::Paragraph { runs } => {
                        ui.label(runs_job(runs, body, false, theme::text(), width));
                        ui.add_space(10.0);
                    }
                    Block::Item {
                        depth,
                        marker,
                        runs,
                    } => {
                        let indent = 8.0 + f32::from(*depth) * 20.0;
                        ui.horizontal_top(|ui| {
                            ui.add_space(indent);
                            ui.label(
                                egui::RichText::new(marker)
                                    .color(theme::ember())
                                    .font(theme::ui_font(body)),
                            );
                            ui.add_space(8.0);
                            ui.add(
                                egui::Label::new(runs_job(
                                    runs,
                                    body,
                                    false,
                                    theme::text(),
                                    width - indent - 28.0,
                                ))
                                .wrap(),
                            );
                        });
                        ui.add_space(4.0);
                    }
                    Block::Quote { runs } => {
                        let top = ui.cursor().top();
                        ui.horizontal_top(|ui| {
                            ui.add_space(16.0);
                            ui.add(
                                egui::Label::new(runs_job(
                                    runs,
                                    body,
                                    false,
                                    theme::text_dim(),
                                    width - 16.0,
                                ))
                                .wrap(),
                            );
                        });
                        let bottom = ui.min_rect().bottom();
                        ui.painter().vline(
                            ui.max_rect().left() + 4.0,
                            top..=bottom,
                            egui::Stroke::new(3.0, theme::teal()),
                        );
                        ui.add_space(10.0);
                    }
                    Block::Code { lines, .. } => {
                        egui::Frame::new()
                            .fill(theme::with_opacity(theme::text(), 0.04))
                            .corner_radius(theme::ROW_RADIUS)
                            .inner_margin(egui::Margin::same(10))
                            .show(ui, |ui| {
                                ui.set_width(width - 20.0);
                                for line in lines {
                                    ui.label(
                                        egui::RichText::new(line)
                                            .font(theme::mono_font(theme::CODE_FONT_SIZE))
                                            .color(theme::text()),
                                    );
                                }
                            });
                        ui.add_space(10.0);
                    }
                    Block::Row { header, cells } => {
                        let text = cells.join("   │   ");
                        let font = if *header {
                            theme::ui_bold_font(body)
                        } else {
                            theme::ui_font(body)
                        };
                        ui.label(egui::RichText::new(text).font(font).color(theme::text()));
                        ui.add_space(3.0);
                        if *header {
                            let y = ui.cursor().top();
                            ui.painter()
                                .hline(ui.max_rect().x_range(), y, theme::divider());
                            ui.add_space(3.0);
                        }
                    }
                    Block::Math { text } => {
                        ui.add_space(4.0);
                        ui.vertical_centered(|ui| {
                            ui.label(
                                egui::RichText::new(text)
                                    .font(theme::ui_font(body + 2.0))
                                    .italics()
                                    .color(theme::text()),
                            );
                        });
                        ui.add_space(8.0);
                    }
                    Block::Rule => {
                        ui.add_space(6.0);
                        let y = ui.cursor().top();
                        ui.painter()
                            .hline(ui.max_rect().x_range(), y, theme::divider());
                        ui.add_space(10.0);
                    }
                }
            }
            if truncated {
                ui.label(
                    egui::RichText::new("Preview shows the start of the file")
                        .color(theme::text_dim()),
                );
            }
        });
}

// -- Images ------------------------------------------------------------------

fn image(ui: &mut Ui, rect: Rect, img: &ImagePreview, texture: &mut Option<egui::TextureHandle>) {
    let texture = texture.get_or_insert_with(|| {
        let pixels = ColorImage::from_rgba_unmultiplied(img.size, &img.rgba);
        ui.ctx()
            .load_texture("ferrite_preview_image", pixels, TextureOptions::LINEAR)
    });
    let size = vec2(img.size[0] as f32, img.size[1] as f32);
    // Fit inside the pane, never upscaling past 2x.
    let scale = (rect.width() / size.x).min(rect.height() / size.y).min(2.0);
    let shown = size * scale;
    let at = Rect::from_min_size(pos2(rect.center().x - shown.x / 2.0, rect.top()), shown);
    // A checkerboard-free backdrop so transparent images stay readable.
    ui.painter().rect_filled(
        at.expand(1.0),
        theme::ROW_RADIUS,
        theme::with_opacity(theme::text(), 0.05),
    );
    egui::Image::from_texture(egui::load::SizedTexture::new(texture.id(), shown))
        .corner_radius(theme::ROW_RADIUS)
        .paint_at(ui, at);
}

// -- Archives ----------------------------------------------------------------

fn archive(ui: &mut Ui, rect: Rect, id: egui::Id, a: &ArchivePreview) {
    let more = a.total_entries.saturating_sub(a.entries.len());
    let footer = if more > 0 {
        theme::PREVIEW_LINE_HEIGHT + 8.0
    } else {
        0.0
    };
    let area = Rect::from_min_max(rect.min, pos2(rect.right(), rect.bottom() - footer));
    let mut area_ui = child(ui, area);
    let row_h = 30.0;
    ScrollArea::vertical()
        .id_salt(id)
        .auto_shrink(false)
        .show_rows(&mut area_ui, row_h, a.entries.len(), |ui, rows| {
            for i in rows {
                let e = &a.entries[i];
                let (row, _) =
                    ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::hover());
                let painter = ui.painter();
                let depth = e.path.trim_end_matches('/').matches('/').count() as f32;
                let left = row.left() + depth.min(8.0) * 14.0;
                let icon = Rect::from_min_size(pos2(left, row.center().y - 7.0), Vec2::splat(14.0));
                if e.is_dir {
                    paint_folder(painter, icon);
                } else {
                    paint_file(painter, icon, theme::file());
                }
                let name = e
                    .path
                    .trim_end_matches('/')
                    .rsplit('/')
                    .next()
                    .unwrap_or(&e.path);
                let size_w = 80.0;
                let job = single_line(
                    name.to_owned(),
                    theme::ui_font(theme::STATUS_FONT_SIZE + 0.5),
                    theme::text(),
                    row.right() - left - 24.0 - size_w,
                );
                let galley = painter.layout_job(job);
                painter.galley(
                    pos2(left + 22.0, row.center().y - galley.size().y / 2.0),
                    galley,
                    theme::text(),
                );
                if !e.is_dir {
                    painter.text(
                        pos2(row.right() - 4.0, row.center().y),
                        Align2::RIGHT_CENTER,
                        format_size(e.size),
                        theme::mono_font(theme::STATUS_FONT_SIZE - 1.0),
                        theme::text_dim(),
                    );
                }
            }
        });
    if more > 0 {
        ui.painter().text(
            pos2(rect.left(), rect.bottom()),
            Align2::LEFT_BOTTOM,
            format!("…and {} more", format_count(more, "entry", "entries")),
            theme::ui_font(theme::STATUS_FONT_SIZE),
            theme::text_dim(),
        );
    }
}
