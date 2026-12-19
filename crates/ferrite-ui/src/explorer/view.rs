//! Painting the explorer: three virtualized columns and the preview pane.
//!
//! Only visible rows are laid out (`ScrollArea::show_rows`), so a column with
//! 100,000 entries costs the same per frame as one with 20.

use egui::text::{LayoutJob, TextWrapping};
use egui::{Align2, Painter, Rect, ScrollArea, Sense, Stroke, Ui, UiBuilder, Vec2, pos2, vec2};
use ferrite_core::entry::{Entry, EntryKind};
use ferrite_core::format::{format_count, format_size};
use ferrite_preview::text::Preview;

use std::path::PathBuf;

use egui::Pos2;

use super::{
    Column, ColumnRole, ColumnStatus, Drag, DropRequest, Explorer, FilePreview, VisibleRow,
    scroll_into_view,
};
use crate::theme;

/// Draws the explorer into the body area and applies mouse input.
pub fn show(ui: &mut Ui, ex: &mut Explorer) {
    let body = ui.max_rect();
    let col_w = column_width(body.width());
    let mut click = None;
    let mut drag_start = None;
    let mut columns = Vec::new();
    ex.visible.clear();
    let visual = ex.visual_range();

    for (i, role) in [ColumnRole::Parent, ColumnRole::Current, ColumnRole::Child]
        .into_iter()
        .enumerate()
    {
        let rect = Rect::from_min_size(
            pos2(body.left() + i as f32 * col_w, body.top()),
            vec2(col_w, body.height()),
        );
        let column = match role {
            ColumnRole::Parent => &mut ex.parent,
            ColumnRole::Current => &mut ex.current,
            ColumnRole::Child => &mut ex.child,
        };
        let range = if role == ColumnRole::Current {
            visual.clone()
        } else {
            None
        };
        columns.push((rect, column.dir.clone()));
        if let Some((index, double)) = column_view(
            ui,
            rect,
            column,
            role,
            range,
            &mut ex.visible,
            &mut drag_start,
        ) {
            click = Some((role, index, double));
        }
        ui.painter()
            .vline(rect.right(), rect.y_range(), theme::divider());
    }

    if let Some((role, index)) = drag_start {
        let paths = ex.drag_paths(role, index);
        if !paths.is_empty() {
            ex.drag = Some(Drag {
                paths,
                hover_dir: None,
            });
        }
    }
    if ex.drag.is_some() {
        drag_and_drop(ui, ex, &columns);
    }

    if ex.show_preview {
        let preview = Rect::from_min_max(pos2(body.left() + 3.0 * col_w, body.top()), body.max);
        preview_pane(ui, preview, ex);
    }

    ex.page_rows = ((body.height() / theme::ROW_HEIGHT) as usize)
        .saturating_sub(1)
        .max(1);
    if let Some((role, index, double)) = click {
        ex.click(role, index);
        if double {
            ex.open();
        }
    }
}

/// Column width for a body of `width`: the design's 310 px when there is room,
/// shrinking (down to a minimum) to keep the preview pane usable.
pub fn column_width(width: f32) -> f32 {
    let fit = (width - theme::MIN_PREVIEW_WIDTH) / 3.0;
    fit.clamp(theme::MIN_COLUMN_WIDTH, theme::COLUMN_WIDTH)
}

/// One column. Returns `(row, double_clicked)` when a row was clicked.
fn column_view(
    ui: &mut Ui,
    rect: Rect,
    column: &mut Column,
    role: ColumnRole,
    visual: Option<std::ops::RangeInclusive<usize>>,
    visible: &mut Vec<VisibleRow>,
    drag_start: &mut Option<(ColumnRole, usize)>,
) -> Option<(usize, bool)> {
    let mut ui = ui.new_child(UiBuilder::new().max_rect(rect));
    ui.set_clip_rect(rect.intersect(ui.clip_rect()));
    ui.spacing_mut().item_spacing = Vec2::ZERO;

    if column.entries.is_empty() {
        column_placeholder(&ui, rect, &column.status);
        return None;
    }

    let mut area = ScrollArea::vertical()
        .id_salt(("ferrite_column", column.dir.as_deref()))
        .auto_shrink(false);
    if std::mem::take(&mut column.scroll_to_selected)
        && let Some(sel) = column.selected
        && let Some(offset) =
            scroll_into_view(sel, theme::ROW_HEIGHT, column.scroll_offset, rect.height())
    {
        area = area.vertical_scroll_offset(offset);
    }

    let selected = column.selected;
    let entries = &column.entries;
    let output = area.show_rows(&mut ui, theme::ROW_HEIGHT, entries.len(), |ui, rows| {
        let mut clicked = None;
        for i in rows {
            let style = if selected == Some(i) {
                RowStyle::Selected
            } else if visual.as_ref().is_some_and(|r| r.contains(&i)) {
                RowStyle::InRange
            } else {
                RowStyle::Plain
            };
            let (rect, click, dragged) = row(ui, &entries[i], style, role);
            if dragged {
                *drag_start = Some((role, i));
            }
            if ui.clip_rect().contains(rect.center()) {
                visible.push(VisibleRow {
                    role,
                    index: i,
                    rect,
                    is_dir: entries[i].is_dir(),
                });
            }
            if let Some(double) = click {
                clicked = Some((i, double));
            }
        }
        clicked
    });
    column.scroll_offset = output.state.offset.y;
    output.inner
}

fn column_placeholder(ui: &Ui, rect: Rect, status: &ColumnStatus) {
    let text = match status {
        ColumnStatus::Unused => return,
        ColumnStatus::Loading | ColumnStatus::Streaming => "Loading…",
        ColumnStatus::Ready => "Empty folder",
        ColumnStatus::Failed(err) => err.as_str(),
    };
    let job = single_line(
        text.to_owned(),
        theme::ui_font(theme::STATUS_FONT_SIZE),
        theme::text_dim(),
        rect.width() - 2.0 * theme::BAR_PADDING_X,
    );
    let galley = ui.painter().layout_job(job);
    let pos = pos2(rect.left() + theme::BAR_PADDING_X, rect.top() + 18.0);
    ui.painter().galley(pos, galley, theme::text_dim());
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowStyle {
    Selected,
    /// Inside the VISUAL range but not the cursor row.
    InRange,
    Plain,
}

/// One 52 px row. Returns its rect, `Some(double_clicked)` when clicked, and
/// whether a drag started on it.
fn row(
    ui: &mut Ui,
    entry: &Entry,
    style: RowStyle,
    role: ColumnRole,
) -> (Rect, Option<bool>, bool) {
    let selected = style == RowStyle::Selected;
    let (rect, response) = ui.allocate_exact_size(
        vec2(ui.available_width(), theme::ROW_HEIGHT),
        Sense::click_and_drag(),
    );
    let pill = rect.shrink2(vec2(theme::ROW_PILL_INSET_X, theme::ROW_PILL_INSET_Y));
    let painter = ui.painter();

    let fill = match (style, role) {
        (RowStyle::Selected, ColumnRole::Current) => Some(theme::SELECTION),
        (RowStyle::Selected, ColumnRole::Parent) => Some(theme::inactive_selection()),
        (RowStyle::InRange, _) => Some(theme::visual_range_fill()),
        _ if response.hovered() => Some(theme::hover_fill()),
        _ => None,
    };
    if let Some(fill) = fill {
        painter.rect_filled(pill, theme::ROW_RADIUS, fill);
    }

    let icon = Rect::from_center_size(
        pos2(
            pill.left() + 14.0 + theme::ROW_ICON_SIZE / 2.0,
            pill.center().y,
        ),
        Vec2::splat(theme::ROW_ICON_SIZE),
    );
    paint_icon(painter, icon, entry);

    let name_left = icon.right() + 12.0;
    let chevron_space = if entry.is_dir() { 22.0 } else { 12.0 };
    let color = if entry.hidden && !selected {
        theme::text_dim()
    } else {
        theme::TEXT
    };
    let job = single_line(
        entry.name.clone(),
        theme::ui_font(theme::ROW_FONT_SIZE),
        color,
        pill.right() - chevron_space - name_left,
    );
    let galley = painter.layout_job(job);
    let pos = pos2(name_left, pill.center().y - galley.size().y / 2.0);
    painter.galley(pos, galley, color);

    if entry.is_dir() {
        paint_chevron(painter, pos2(pill.right() - 14.0, pill.center().y));
    }

    let click = if response.double_clicked() {
        Some(true)
    } else if response.clicked() {
        Some(false)
    } else {
        None
    };
    (rect, click, response.drag_started())
}

/// Drop target under `pointer`: a folder row, else the column's folder.
fn drop_target(
    ex: &Explorer,
    columns: &[(Rect, Option<PathBuf>)],
    pointer: Pos2,
) -> Option<(PathBuf, Option<Rect>)> {
    if let Some(row) = ex
        .visible
        .iter()
        .find(|r| r.is_dir && r.rect.contains(pointer))
    {
        let column = match row.role {
            ColumnRole::Parent => &ex.parent,
            ColumnRole::Current => &ex.current,
            ColumnRole::Child => &ex.child,
        };
        if let (Some(dir), Some(entry)) = (&column.dir, column.entries.get(row.index)) {
            return Some((dir.join(&entry.name), Some(row.rect)));
        }
    }
    columns
        .iter()
        .find(|(rect, _)| rect.contains(pointer))
        .and_then(|(_, dir)| dir.clone().map(|d| (d, None)))
}

/// While dragging: highlight the target, draw a label by the pointer, and
/// record the drop on release (Ctrl held = copy).
fn drag_and_drop(ui: &Ui, ex: &mut Explorer, columns: &[(Rect, Option<PathBuf>)]) {
    let ctx = ui.ctx().clone();
    let Some(pointer) = ctx.pointer_latest_pos() else {
        return;
    };
    let target = drop_target(ex, columns, pointer);
    let copy = ctx.input(|i| i.modifiers.command);
    let layer = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Tooltip,
        egui::Id::new("ferrite_drag"),
    ));

    if let Some((_, Some(row_rect))) = &target {
        let pill = row_rect.shrink2(vec2(theme::ROW_PILL_INSET_X, theme::ROW_PILL_INSET_Y));
        layer.rect_stroke(
            pill,
            theme::ROW_RADIUS,
            Stroke::new(2.0, theme::EMBER),
            egui::StrokeKind::Inside,
        );
    }
    let Some(drag) = &mut ex.drag else { return };
    drag.hover_dir = target.as_ref().map(|(d, _)| d.clone());
    let what = match drag.paths.as_slice() {
        [one] => one
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        many => format_count(many.len(), "item", "items"),
    };
    let verb = if copy { "Copy" } else { "Move" };
    let label = match &drag.hover_dir {
        Some(dir) => format!(
            "{verb} {what} to {}",
            dir.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| dir.display().to_string())
        ),
        None => what,
    };
    let galley = layer.layout_no_wrap(label, theme::ui_font(theme::STATUS_FONT_SIZE), theme::TEXT);
    let rect = Rect::from_min_size(pointer + vec2(16.0, 12.0), galley.size() + vec2(20.0, 12.0));
    layer.rect_filled(rect, theme::CHIP_RADIUS, theme::POPUP);
    layer.rect_stroke(
        rect,
        theme::CHIP_RADIUS,
        Stroke::new(1.0, theme::with_opacity(theme::EMBER, 0.6)),
        egui::StrokeKind::Inside,
    );
    layer.galley(rect.min + vec2(10.0, 6.0), galley, theme::TEXT);

    if ctx.input(|i| i.pointer.any_released()) {
        let paths = std::mem::take(&mut drag.paths);
        ex.drag = None;
        if let Some((dest, _)) = target {
            ex.drop = Some(DropRequest { paths, dest, copy });
        }
    } else {
        ctx.request_repaint();
    }
}

/// A one-line layout that ends in `…` when it does not fit.
pub(crate) fn single_line(
    text: String,
    font: egui::FontId,
    color: egui::Color32,
    max_width: f32,
) -> LayoutJob {
    let mut job = LayoutJob::simple_singleline(text, font, color);
    job.wrap = TextWrapping {
        max_width: max_width.max(0.0),
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    job
}

// ---------------------------------------------------------------------------
// Icons
// ---------------------------------------------------------------------------

fn paint_icon(painter: &Painter, rect: Rect, entry: &Entry) {
    match entry.kind {
        EntryKind::Dir => paint_folder(painter, rect),
        EntryKind::File => paint_file(painter, rect, theme::FILE),
        EntryKind::BrokenLink => paint_file(painter, rect, theme::GIT_IGNORED),
    }
}

/// Folder: a body with a small tab on top, in the folder color.
pub(crate) fn paint_folder(painter: &Painter, rect: Rect) {
    let s = rect.width() / 18.0;
    let at = |x: f32, y: f32| pos2(rect.left() + x * s, rect.top() + y * s);
    let radius = (2.5 * s).round() as u8;
    painter.rect_filled(
        Rect::from_min_max(at(0.0, 2.0), at(8.0, 7.0)),
        radius,
        theme::FOLDER,
    );
    painter.rect_filled(
        Rect::from_min_max(at(0.0, 4.0), at(18.0, 16.0)),
        radius,
        theme::FOLDER,
    );
}

/// File: a page with two text lines cut out of it.
pub(crate) fn paint_file(painter: &Painter, rect: Rect, color: egui::Color32) {
    let s = rect.width() / 18.0;
    let at = |x: f32, y: f32| pos2(rect.left() + x * s, rect.top() + y * s);
    painter.rect_filled(
        Rect::from_min_max(at(2.5, 0.0), at(15.5, 18.0)),
        (2.5 * s).round() as u8,
        color,
    );
    let line = Stroke::new(1.5 * s, theme::SUNK);
    painter.line_segment([at(5.5, 7.0), at(12.5, 7.0)], line);
    painter.line_segment([at(5.5, 11.0), at(10.5, 11.0)], line);
}

fn paint_chevron(painter: &Painter, center: egui::Pos2) {
    let stroke = Stroke::new(1.5, theme::with_opacity(theme::TEXT, 0.35));
    let (dx, dy) = (2.5, 4.5);
    painter.line_segment(
        [
            pos2(center.x - dx, center.y - dy),
            pos2(center.x + dx, center.y),
        ],
        stroke,
    );
    painter.line_segment(
        [
            pos2(center.x + dx, center.y),
            pos2(center.x - dx, center.y + dy),
        ],
        stroke,
    );
}

// ---------------------------------------------------------------------------
// Preview pane
// ---------------------------------------------------------------------------

const PREVIEW_ICON: f32 = 30.0;
const PREVIEW_HEADER: f32 = 64.0;

fn preview_pane(ui: &mut Ui, rect: Rect, ex: &Explorer) {
    ui.painter().rect_filled(rect, 0, theme::SUNK);
    let Some(entry) = ex.current.selected_entry() else {
        return;
    };
    let inner = rect.shrink(theme::PREVIEW_PADDING);
    if inner.width() <= 0.0 || inner.height() <= 0.0 {
        return;
    }

    let subtitle = if entry.is_dir() {
        folder_summary(&ex.child)
    } else {
        format_size(entry.size)
    };
    let header = Rect::from_min_size(inner.min, vec2(inner.width(), PREVIEW_HEADER));
    preview_header(ui, header, entry, &subtitle);

    if let Some(file) = ex.preview.as_ref().filter(|p| p.entry.name == entry.name) {
        let body = Rect::from_min_max(pos2(inner.left(), header.bottom() + 14.0), inner.max);
        file_body(ui, body, file);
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

fn preview_header(ui: &Ui, rect: Rect, entry: &Entry, subtitle: &str) {
    let painter = ui.painter();
    let icon = Rect::from_min_size(
        pos2(rect.left(), rect.top() + 4.0),
        Vec2::splat(PREVIEW_ICON),
    );
    paint_icon(painter, icon, entry);

    let text_left = icon.right() + 14.0;
    let width = rect.right() - text_left;
    let title = painter.layout_job(single_line(
        entry.name.clone(),
        theme::ui_bold_font(theme::PREVIEW_TITLE_FONT_SIZE),
        theme::TEXT,
        width,
    ));
    painter.galley(pos2(text_left, rect.top()), title, theme::TEXT);
    let sub = painter.layout_job(single_line(
        subtitle.to_owned(),
        theme::mono_font(theme::STATUS_FONT_SIZE),
        theme::text_dim(),
        width,
    ));
    painter.galley(pos2(text_left, rect.top() + 24.0), sub, theme::text_dim());
    painter.hline(rect.x_range(), rect.bottom(), theme::divider());
}

fn file_body(ui: &mut Ui, rect: Rect, file: &FilePreview) {
    let message = match &file.content {
        None => return,
        Some(Preview::Empty) => "Empty file",
        Some(Preview::Binary) => "Binary file · no text preview",
        Some(Preview::Failed(err)) => err.as_str(),
        Some(Preview::Text { lines, truncated }) => {
            text_lines(ui, rect, file, lines, *truncated);
            return;
        }
    };
    ui.painter().text(
        rect.left_top(),
        Align2::LEFT_TOP,
        message,
        theme::ui_font(theme::STATUS_FONT_SIZE),
        theme::text_dim(),
    );
}

/// Virtualized text with a line-number gutter.
fn text_lines(ui: &mut Ui, rect: Rect, file: &FilePreview, lines: &[String], truncated: bool) {
    let footer = if truncated {
        theme::PREVIEW_LINE_HEIGHT + 8.0
    } else {
        0.0
    };
    let area_rect = Rect::from_min_max(rect.min, pos2(rect.right(), rect.bottom() - footer));
    let mut area_ui = ui.new_child(UiBuilder::new().max_rect(area_rect));
    area_ui.set_clip_rect(area_rect.intersect(ui.clip_rect()));
    area_ui.spacing_mut().item_spacing = Vec2::ZERO;

    let font = theme::mono_font(theme::CODE_FONT_SIZE);
    let digits = lines.len().max(1).ilog10() as usize + 1;
    let gutter = ui
        .painter()
        .layout_no_wrap("0".repeat(digits), font.clone(), theme::TEXT)
        .size()
        .x
        + 16.0;
    let number_color = theme::with_opacity(theme::TEXT, 0.3);

    ScrollArea::vertical()
        .id_salt(("ferrite_preview", &file.path))
        .auto_shrink(false)
        .show_rows(
            &mut area_ui,
            theme::PREVIEW_LINE_HEIGHT,
            lines.len(),
            |ui, rows| {
                for i in rows {
                    let (row, _) = ui.allocate_exact_size(
                        vec2(ui.available_width(), theme::PREVIEW_LINE_HEIGHT),
                        Sense::hover(),
                    );
                    let painter = ui.painter();
                    let y = row.center().y;
                    painter.text(
                        pos2(row.left() + gutter - 16.0, y),
                        Align2::RIGHT_CENTER,
                        i + 1,
                        font.clone(),
                        number_color,
                    );
                    painter.text(
                        pos2(row.left() + gutter, y),
                        Align2::LEFT_CENTER,
                        &lines[i],
                        font.clone(),
                        theme::TEXT,
                    );
                }
            },
        );

    if truncated {
        ui.painter().text(
            pos2(rect.left(), rect.bottom()),
            Align2::LEFT_BOTTOM,
            "Preview shows the start of the file",
            theme::ui_font(theme::STATUS_FONT_SIZE),
            theme::text_dim(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::Action;
    use crate::workers::Workers;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    fn synthetic_entries(n: usize) -> Vec<Entry> {
        (0..n)
            .map(|i| Entry {
                name: format!("file_{i:06}.txt"),
                kind: if i % 100 == 0 {
                    EntryKind::Dir
                } else {
                    EntryKind::File
                },
                size: i as u64,
                modified: None,
                hidden: false,
                is_symlink: false,
            })
            .collect()
    }

    /// An explorer whose current column holds `n` in-memory entries.
    fn big_explorer(n: usize) -> Explorer {
        let missing = std::env::temp_dir().join("ferrite-missing-dir-for-tests");
        let mut ex = Explorer::new(Workers::new(|| {}), missing);
        ex.parent = Column::default();
        ex.current = Column {
            dir: Some(PathBuf::from("big")),
            entries: synthetic_entries(n),
            selected: Some(1),
            status: ColumnStatus::Ready,
            ..Column::default()
        };
        ex.child = Column::default();
        ex
    }

    /// Renders frames of a 100,000-entry column while jumping through it and
    /// checks the per-frame CPU cost (layout + tessellation). The budget is
    /// only enforced in release builds; debug builds just exercise the path.
    #[test]
    fn frame_time_with_100k_rows() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx);
        let mut ex = big_explorer(100_000);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1240.0, 740.0))),
            ..Default::default()
        };

        let frame = |ex: &mut Explorer| {
            let start = Instant::now();
            let out = ctx.run_ui(input.clone(), |ui| show(ui, ex));
            let _ = ctx.tessellate(out.shapes, out.pixels_per_point);
            start.elapsed()
        };
        for _ in 0..3 {
            frame(&mut ex); // warm up fonts and galley caches
        }
        let mut worst = Duration::ZERO;
        let mut total = Duration::ZERO;
        let frames = 60;
        for _ in 0..frames {
            ex.perform(Action::PageDown);
            let t = frame(&mut ex);
            worst = worst.max(t);
            total += t;
        }
        let avg = total / frames;
        println!("100k rows: avg frame {avg:?}, worst {worst:?}");
        assert!(
            ex.current.selected.unwrap() > 100,
            "selection should have moved"
        );
        if !cfg!(debug_assertions) {
            assert!(avg < Duration::from_millis(8), "avg frame {avg:?}");
            assert!(worst < Duration::from_millis(16), "worst frame {worst:?}");
        }
    }

    #[test]
    fn columns_use_design_width_when_there_is_room() {
        assert_eq!(column_width(1400.0), theme::COLUMN_WIDTH);
    }

    #[test]
    fn columns_shrink_but_not_below_minimum() {
        let w = column_width(900.0);
        assert!((theme::MIN_COLUMN_WIDTH..theme::COLUMN_WIDTH).contains(&w));
        assert_eq!(column_width(300.0), theme::MIN_COLUMN_WIDTH);
    }
}
