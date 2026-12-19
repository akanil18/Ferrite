//! Painting the explorer: three virtualized columns and the preview pane.
//!
//! Only visible rows are laid out (`ScrollArea::show_rows`), so a column with
//! 100,000 entries costs the same per frame as one with 20.

use egui::text::{LayoutJob, TextWrapping};
use egui::{Painter, Rect, ScrollArea, Sense, Stroke, Ui, UiBuilder, Vec2, pos2, vec2};
use ferrite_core::entry::{Entry, EntryKind};
use ferrite_core::format::format_count;
use ferrite_index::git::{Badge, RepoStatus};
use ferrite_index::sizes::DirSizes;

use std::path::PathBuf;

use egui::Pos2;

use super::{
    Column, ColumnRole, ColumnStatus, Drag, DropRequest, Explorer, VisibleRow, scroll_into_view,
};
use crate::theme;

/// A place another pane can drop dragged files: a folder row or a column.
#[derive(Clone, Debug)]
pub struct DropZone {
    pub rect: Rect,
    pub dir: PathBuf,
    /// A folder row (highlighted as the target) rather than a whole column.
    pub row: bool,
}

/// Where the columns and the preview go in a body of a given size.
#[derive(Clone, Debug, PartialEq)]
pub struct ColumnsLayout {
    pub columns: Vec<(ColumnRole, Rect)>,
    pub preview: Option<Rect>,
}

/// Lays out the columns: three of up to 310 px plus the preview when there
/// is room; narrower panes drop the preview, then the parent, then the
/// child column.
pub fn columns_layout(body: Rect, show_preview: bool) -> ColumnsLayout {
    let w = body.width();
    let min = theme::MIN_COLUMN_WIDTH;
    let preview_room = if show_preview {
        theme::MIN_PREVIEW_WIDTH
    } else {
        0.0
    };
    let (roles, preview): (&[ColumnRole], bool) = if w >= 3.0 * min + preview_room {
        (&ColumnRole::ALL, show_preview)
    } else if w >= 3.0 * min {
        (&ColumnRole::ALL, false)
    } else if w >= 2.0 * min {
        (&[ColumnRole::Current, ColumnRole::Child], false)
    } else {
        (&[ColumnRole::Current], false)
    };
    let n = roles.len() as f32;
    let col_w = if preview {
        ((w - theme::MIN_PREVIEW_WIDTH) / n).clamp(min, theme::COLUMN_WIDTH)
    } else if show_preview || roles.len() < 3 {
        w / n
    } else {
        (w / n).min(theme::COLUMN_WIDTH)
    };
    let columns = roles
        .iter()
        .enumerate()
        .map(|(i, role)| {
            let rect = Rect::from_min_size(
                pos2(body.left() + i as f32 * col_w, body.top()),
                vec2(col_w, body.height()),
            );
            (*role, rect)
        })
        .collect();
    let preview =
        preview.then(|| Rect::from_min_max(pos2(body.left() + n * col_w, body.top()), body.max));
    ColumnsLayout { columns, preview }
}

/// Draws the explorer into the body area and applies mouse input. `others`
/// are drop zones of the other panes (from the last frame), so files can be
/// dragged between panes. Returns this pane's drop zones.
pub fn show(ui: &mut Ui, ex: &mut Explorer, others: &[DropZone]) -> Vec<DropZone> {
    let body = ui.max_rect();
    let layout = columns_layout(body, ex.show_preview);
    let mut click = None;
    let mut drag_start = None;
    let mut columns = Vec::new();
    ex.visible.clear();
    let visual = ex.visual_range();
    let git = ex.git.clone();
    let sizes = ex
        .sizes
        .clone()
        .filter(|s| ex.size_bars && ex.current.dir.as_deref() == Some(s.dir.as_path()));

    for &(role, rect) in &layout.columns {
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
        let info = RowInfo {
            visual: range,
            git: git.as_deref(),
            sizes: sizes.as_deref().filter(|_| role == ColumnRole::Current),
        };
        if let Some((index, double)) = column_view(
            ui,
            rect,
            column,
            role,
            &info,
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
    let mut zones = drop_zones(ex, &columns);
    if ex.drag.is_some() {
        zones.extend(others.iter().cloned());
        drag_and_drop(ui, ex, &zones);
        zones = drop_zones(ex, &columns);
    }

    if let Some(preview) = layout.preview {
        super::preview_view::show(ui, preview, ex);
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
    zones
}

/// Folder rows first (they win over the column behind them), then columns.
fn drop_zones(ex: &Explorer, columns: &[(Rect, Option<PathBuf>)]) -> Vec<DropZone> {
    let rows = ex.visible.iter().filter(|r| r.is_dir).filter_map(|row| {
        let column = match row.role {
            ColumnRole::Parent => &ex.parent,
            ColumnRole::Current => &ex.current,
            ColumnRole::Child => &ex.child,
        };
        let dir = column.dir.as_ref()?;
        let entry = column.entries.get(row.index)?;
        Some(DropZone {
            rect: row.rect,
            dir: dir.join(&entry.name),
            row: true,
        })
    });
    let cols = columns.iter().filter_map(|(rect, dir)| {
        Some(DropZone {
            rect: *rect,
            dir: dir.clone()?,
            row: false,
        })
    });
    rows.chain(cols).collect()
}

/// One column. Returns `(row, double_clicked)` when a row was clicked.
fn column_view(
    ui: &mut Ui,
    rect: Rect,
    column: &mut Column,
    role: ColumnRole,
    info: &RowInfo,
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
    let dir = column.dir.as_deref();
    let total = info.sizes.map_or(0, DirSizes::total);
    let output = area.show_rows(&mut ui, theme::ROW_HEIGHT, entries.len(), |ui, rows| {
        let mut clicked = None;
        for i in rows {
            let style = if selected == Some(i) {
                RowStyle::Selected
            } else if info.visual.as_ref().is_some_and(|r| r.contains(&i)) {
                RowStyle::InRange
            } else {
                RowStyle::Plain
            };
            let entry = &entries[i];
            let extra = RowExtra {
                badge: match (info.git, dir) {
                    (Some(git), Some(dir)) => git.badge(&dir.join(&entry.name)),
                    _ => None,
                },
                share: info.sizes.filter(|_| total > 0).map(|sizes| {
                    let size = if entry.is_dir() {
                        sizes.get(&entry.name).unwrap_or(0)
                    } else {
                        entry.size
                    };
                    (size as f64 / total as f64).min(1.0) as f32
                }),
            };
            let (rect, click, dragged) = row(ui, entry, style, role, extra);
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

/// What rows of one column can show besides the name.
struct RowInfo<'a> {
    /// The VISUAL range (current column only).
    visual: Option<std::ops::RangeInclusive<usize>>,
    git: Option<&'a RepoStatus>,
    /// Sizes of the column's children, for size bars.
    sizes: Option<&'a DirSizes>,
}

/// Per-row extras: a git badge and the share of the parent's size.
#[derive(Clone, Copy, Default)]
struct RowExtra {
    badge: Option<Badge>,
    share: Option<f32>,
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
    extra: RowExtra,
) -> (Rect, Option<bool>, bool) {
    let selected = style == RowStyle::Selected;
    let (rect, response) = ui.allocate_exact_size(
        vec2(ui.available_width(), theme::ROW_HEIGHT),
        Sense::click_and_drag(),
    );
    let pill = rect.shrink2(vec2(theme::ROW_PILL_INSET_X, theme::ROW_PILL_INSET_Y));
    let mut painter = ui.painter().clone();

    // Bars too thin to read are left out rather than drawn as slivers.
    let bar_width = pill.width() * extra.share.unwrap_or(0.0);
    if bar_width >= 4.0 {
        let bar = Rect::from_min_size(pill.min, vec2(bar_width, pill.height()));
        let radius = (bar_width / 2.0).min(f32::from(theme::ROW_RADIUS));
        painter.rect_filled(bar, radius, theme::size_bar());
    }
    let fill = match (style, role) {
        (RowStyle::Selected, ColumnRole::Current) => Some(theme::selection()),
        (RowStyle::Selected, ColumnRole::Parent) => Some(theme::inactive_selection()),
        (RowStyle::InRange, _) => Some(theme::visual_range_fill()),
        _ if response.hovered() => Some(theme::hover_fill()),
        _ => None,
    };
    if let Some(fill) = fill {
        painter.rect_filled(pill, theme::ROW_RADIUS, fill);
    }
    if extra.badge == Some(Badge::Ignored) && !selected {
        painter.multiply_opacity(theme::GIT_IGNORED_OPACITY);
    }
    let painter = &painter;

    let icon = Rect::from_center_size(
        pos2(
            pill.left() + 14.0 + theme::ROW_ICON_SIZE / 2.0,
            pill.center().y,
        ),
        Vec2::splat(theme::ROW_ICON_SIZE),
    );
    paint_icon(painter, icon, entry);

    let name_left = icon.right() + 12.0;
    let mut chevron_space = if entry.is_dir() { 22.0 } else { 12.0 };
    if let Some((letter, color)) = extra.badge.and_then(badge_style) {
        let galley = painter.layout_no_wrap(
            letter.to_owned(),
            theme::mono_medium_font(theme::BADGE_FONT_SIZE),
            color,
        );
        let x = pill.right() - chevron_space - 6.0 - galley.size().x;
        painter.galley(
            pos2(x, pill.center().y - galley.size().y / 2.0),
            galley.clone(),
            color,
        );
        chevron_space += galley.size().x + 12.0;
    }
    let color = if entry.hidden && !selected {
        theme::text_dim()
    } else {
        theme::text()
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

/// Letter and color of a git badge (ignored rows are dimmed instead).
fn badge_style(badge: Badge) -> Option<(&'static str, egui::Color32)> {
    match badge {
        Badge::Modified => Some((badge.letter(), theme::git_modified())),
        Badge::Added => Some((badge.letter(), theme::success())),
        Badge::Ignored => None,
    }
}

/// Drop target under `pointer`: rows come before columns in `zones`.
fn drop_target(zones: &[DropZone], pointer: Pos2) -> Option<&DropZone> {
    let rows = zones.iter().filter(|z| z.row);
    let cols = zones.iter().filter(|z| !z.row);
    rows.chain(cols).find(|z| z.rect.contains(pointer))
}

/// While dragging: highlight the target, draw a label by the pointer, and
/// record the drop on release (Ctrl held = copy).
fn drag_and_drop(ui: &Ui, ex: &mut Explorer, zones: &[DropZone]) {
    let ctx = ui.ctx().clone();
    let Some(pointer) = ctx.pointer_latest_pos() else {
        return;
    };
    let target = drop_target(zones, pointer);
    let copy = ctx.input(|i| i.modifiers.command);
    let layer = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Tooltip,
        egui::Id::new("ferrite_drag"),
    ));

    if let Some(zone) = target.filter(|z| z.row) {
        let pill = zone
            .rect
            .shrink2(vec2(theme::ROW_PILL_INSET_X, theme::ROW_PILL_INSET_Y));
        layer.rect_stroke(
            pill,
            theme::ROW_RADIUS,
            Stroke::new(2.0, theme::ember()),
            egui::StrokeKind::Inside,
        );
    }
    let Some(drag) = &mut ex.drag else { return };
    drag.hover_dir = target.map(|z| z.dir.clone());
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
    let galley = layer.layout_no_wrap(
        label,
        theme::ui_font(theme::STATUS_FONT_SIZE),
        theme::text(),
    );
    let rect = Rect::from_min_size(pointer + vec2(16.0, 12.0), galley.size() + vec2(20.0, 12.0));
    layer.rect_filled(rect, theme::CHIP_RADIUS, theme::popup());
    layer.rect_stroke(
        rect,
        theme::CHIP_RADIUS,
        Stroke::new(1.0, theme::with_opacity(theme::ember(), 0.6)),
        egui::StrokeKind::Inside,
    );
    layer.galley(rect.min + vec2(10.0, 6.0), galley, theme::text());

    if ctx.input(|i| i.pointer.any_released()) {
        let paths = std::mem::take(&mut drag.paths);
        ex.drag = None;
        if let Some(zone) = target {
            ex.drop = Some(DropRequest {
                paths,
                dest: zone.dir.clone(),
                copy,
            });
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

pub(crate) fn paint_icon(painter: &Painter, rect: Rect, entry: &Entry) {
    match entry.kind {
        EntryKind::Dir => paint_folder(painter, rect),
        EntryKind::File => paint_file(painter, rect, theme::file()),
        EntryKind::BrokenLink => paint_file(painter, rect, theme::git_ignored()),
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
        theme::folder(),
    );
    painter.rect_filled(
        Rect::from_min_max(at(0.0, 4.0), at(18.0, 16.0)),
        radius,
        theme::folder(),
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
    let line = Stroke::new(1.5 * s, theme::sunk());
    painter.line_segment([at(5.5, 7.0), at(12.5, 7.0)], line);
    painter.line_segment([at(5.5, 11.0), at(10.5, 11.0)], line);
}

fn paint_chevron(painter: &Painter, center: egui::Pos2) {
    let stroke = Stroke::new(1.5, theme::with_opacity(theme::text(), 0.35));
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
            let out = ctx.run_ui(input.clone(), |ui| {
                show(ui, ex, &[]);
            });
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

    fn layout(width: f32, preview: bool) -> ColumnsLayout {
        columns_layout(
            Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 500.0)),
            preview,
        )
    }

    #[test]
    fn columns_use_design_width_when_there_is_room() {
        let l = layout(1400.0, true);
        assert_eq!(l.columns.len(), 3);
        assert_eq!(l.columns[0].1.width(), theme::COLUMN_WIDTH);
        assert_eq!(l.preview.unwrap().left(), 3.0 * theme::COLUMN_WIDTH);
    }

    #[test]
    fn narrow_panes_drop_preview_then_columns() {
        let l = layout(900.0, true);
        let w = l.columns[0].1.width();
        assert!((theme::MIN_COLUMN_WIDTH..theme::COLUMN_WIDTH).contains(&w));
        assert!(l.preview.is_some());

        let l = layout(3.0 * theme::MIN_COLUMN_WIDTH + 10.0, true);
        assert_eq!((l.columns.len(), l.preview), (3, None));
        let l = layout(2.0 * theme::MIN_COLUMN_WIDTH + 10.0, true);
        let roles: Vec<_> = l.columns.iter().map(|c| c.0).collect();
        assert_eq!(roles, [ColumnRole::Current, ColumnRole::Child]);
        let l = layout(200.0, true);
        assert_eq!(l.columns.len(), 1);
        assert_eq!(l.columns[0].1.width(), 200.0);
    }
}
