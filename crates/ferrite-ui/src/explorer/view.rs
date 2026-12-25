//! Painting the explorer: three virtualized columns and the preview pane.
//!
//! Only visible rows are laid out (`ScrollArea::show_rows`), so a column with
//! 100,000 entries costs the same per frame as one with 20.

use egui::text::{LayoutJob, TextWrapping};
use egui::{Painter, Rect, ScrollArea, Sense, Stroke, Ui, UiBuilder, Vec2, pos2, vec2};
use ferrite_core::compare::Diff;
use ferrite_core::entry::{Entry, EntryKind};
use ferrite_core::format::format_count;
use ferrite_core::name_filter::NameFilter;
use ferrite_core::tags::Tags;
use ferrite_index::git::{Badge, RepoStatus};
use ferrite_index::sizes::DirSizes;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::Pos2;

use super::grouping::{GroupBy, Groups, Slot, ViewMode};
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

/// Lays out the columns at the pane's preferred `widths` (parent, current,
/// child) plus the preview when there is room. When the body is too narrow
/// the part of each column above the minimum shrinks in proportion; narrower
/// panes drop the preview, then the parent, then the child column.
pub fn columns_layout(body: Rect, show_preview: bool, widths: &ColumnWidths) -> ColumnsLayout {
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
    let sizes: Vec<f32> = if roles.len() == 3 && (preview || !show_preview) {
        fit_widths(&widths.0, w - if preview { preview_room } else { 0.0 })
    } else {
        // Too small for the preview it wants: the columns share the body.
        vec![w / n; roles.len()]
    };
    let mut x = body.left();
    let columns = roles
        .iter()
        .zip(&sizes)
        .map(|(role, &cw)| {
            let rect = Rect::from_min_size(pos2(x, body.top()), vec2(cw, body.height()));
            x += cw;
            (*role, rect)
        })
        .collect();
    let preview = preview.then(|| Rect::from_min_max(pos2(x, body.top()), body.max));
    ColumnsLayout { columns, preview }
}

/// `wanted` widths if they fit in `room`; otherwise each keeps the minimum
/// plus its share of what is left above the minimums.
fn fit_widths(wanted: &[f32; 3], room: f32) -> Vec<f32> {
    let min = theme::MIN_COLUMN_WIDTH;
    if wanted.iter().sum::<f32>() <= room {
        return wanted.to_vec();
    }
    let excess: f32 = wanted.iter().map(|w| w - min).sum();
    let left = (room - 3.0 * min).max(0.0);
    wanted
        .iter()
        .map(|w| {
            if excess > 0.0 {
                min + (w - min) * left / excess
            } else {
                min
            }
        })
        .collect()
}

/// Preferred widths of the parent, current and child columns of a pane.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColumnWidths(pub [f32; 3]);

impl Default for ColumnWidths {
    fn default() -> Self {
        Self([theme::COLUMN_WIDTH; 3])
    }
}

impl ColumnWidths {
    /// The same widths, each kept between the minimum and maximum.
    pub fn clamped(self) -> Self {
        Self(
            self.0
                .map(|w| w.clamp(theme::MIN_COLUMN_WIDTH, theme::MAX_COLUMN_WIDTH)),
        )
    }

    /// Every column `factor` times as wide (keyboard resizing).
    pub fn scaled(self, factor: f32) -> Self {
        Self(self.0.map(|w| w * factor)).clamped()
    }
}

/// Lets the user drag the line after each column to resize it (the last
/// one sizes the preview); double-click puts the default widths back.
fn column_dividers(ui: &mut Ui, ex: &mut Explorer, layout: &ColumnsLayout, body: Rect) {
    let resizable = layout.columns.len() == 3;
    for (i, &(_, rect)) in layout.columns.iter().enumerate() {
        let mut stroke = theme::divider();
        if resizable {
            let hit = Rect::from_center_size(
                pos2(rect.right(), rect.center().y),
                vec2(theme::DIVIDER_GRAB, rect.height()),
            );
            let response = ui.interact(
                hit,
                ui.id().with(("column_divider", i)),
                Sense::click_and_drag(),
            );
            if response.hovered() || response.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                stroke = Stroke::new(2.0, theme::ember());
            }
            if response.double_clicked() {
                ex.widths = ColumnWidths::default();
                ex.widths_changed = true;
            } else if response.dragged() {
                // Start from what is drawn (the layout may have shrunk them).
                let mut widths = layout.columns.iter().map(|(_, r)| r.width());
                ex.widths.0 = std::array::from_fn(|_| widths.next().unwrap_or(theme::COLUMN_WIDTH));
                let preview_room = if layout.preview.is_some() {
                    theme::MIN_PREVIEW_WIDTH
                } else {
                    0.0
                };
                let others: f32 = (0..3).filter(|&j| j != i).map(|j| ex.widths.0[j]).sum();
                let max = (body.width() - preview_room - others)
                    .clamp(theme::MIN_COLUMN_WIDTH, theme::MAX_COLUMN_WIDTH);
                ex.widths.0[i] =
                    (ex.widths.0[i] + response.drag_delta().x).clamp(theme::MIN_COLUMN_WIDTH, max);
            }
            if response.drag_stopped() {
                ex.widths_changed = true;
            }
        }
        ui.painter().vline(rect.right(), rect.y_range(), stroke);
    }
}

/// Draws the explorer into the body area and applies mouse input. `others`
/// are drop zones of the other panes (from the last frame), so files can be
/// dragged between panes. Returns this pane's drop zones.
pub fn show(ui: &mut Ui, ex: &mut Explorer, others: &[DropZone]) -> Vec<DropZone> {
    let full = ui.max_rect();
    let list = ex.view == ViewMode::List;
    let grid = ex.view == ViewMode::Grid;
    let layout = if list || grid {
        list_layout(full, ex.show_preview, list)
    } else {
        columns_layout(full, ex.show_preview, &ex.widths)
    };
    let body = full;
    if list && let Some(&(_, rect)) = layout.columns.first() {
        list_header(ui, ex, rect);
    }
    let mut click = None;
    let mut gestures = Gestures::default();
    let mut columns = Vec::new();
    ex.visible.clear();
    let visual = ex.visual_range();
    let git = ex.git.clone();
    let tags = Arc::clone(&ex.tags);
    let mods = ui.input(|i| i.modifiers);
    let details = ex.details || list;
    let sizes = ex.sizes.clone().filter(|s| {
        (ex.size_bars || details) && ex.current.dir.as_deref() == Some(s.dir.as_path())
    });
    let groups = ex.current_groups().cloned().filter(|_| list);
    let today = details.then(|| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        ferrite_core::time::local_day_start(now)
    });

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
        let picked = match &ex.picked {
            Some((dir, names))
                if role == ColumnRole::Current && column.dir.as_ref() == Some(dir) =>
            {
                Some(names)
            }
            _ => None,
        };
        let diffs = match &ex.diffs {
            Some((dir, diffs))
                if role == ColumnRole::Current && column.dir.as_ref() == Some(dir) =>
            {
                Some(&**diffs)
            }
            _ => None,
        };
        let info = RowInfo {
            diffs,
            visual: range,
            picked,
            git: git.as_deref(),
            tags: &tags,
            sizes: sizes.as_deref().filter(|_| role == ColumnRole::Current),
            bars: ex.size_bars,
            details: today.filter(|_| role == ColumnRole::Current),
            hide_extensions: ex.hide_extensions,
            groups: groups.as_ref().filter(|_| role == ColumnRole::Current),
        };
        let clicked = if grid && role == ColumnRole::Current {
            let cells = Cells {
                thumbs: &mut ex.thumbs,
                cols: &mut ex.grid_cols,
            };
            grid_view(
                ui,
                rect,
                column,
                &info,
                cells,
                &mut ex.visible,
                &mut gestures,
            )
        } else {
            column_view(
                ui,
                rect,
                column,
                role,
                &info,
                &mut ex.visible,
                &mut gestures,
            )
        };
        if let Some((index, double)) = clicked {
            click = Some((role, index, double));
        }
    }
    column_dividers(ui, ex, &layout, body);
    if let Some(&(_, rect)) = layout
        .columns
        .iter()
        .find(|(r, _)| *r == ColumnRole::Current)
        && let Some(pos) = selection_box(ui, ex, rect, mods)
    {
        ex.menu_request = Some((pos, false));
    }
    if let Some((role, index, pos)) = gestures.menu {
        // Right-clicking outside the selection selects that row first.
        let name = match role {
            ColumnRole::Parent => &ex.parent,
            ColumnRole::Current => &ex.current,
            ColumnRole::Child => &ex.child,
        }
        .entries
        .get(index)
        .map(|e| e.name.clone());
        let kept = role == ColumnRole::Current
            && (ex.visual_range().is_some_and(|r| r.contains(&index))
                || name
                    .as_ref()
                    .is_some_and(|n| ex.picked.as_ref().is_some_and(|(_, p)| p.contains(n))));
        if !kept {
            ex.click_with(role, index, egui::Modifiers::NONE);
        }
        ex.menu_request = Some((pos, true));
    }

    if let Some((role, index)) = gestures.drag_start {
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

    if grid {
        ex.thumbs.end_frame();
    }
    let row_height = if grid {
        theme::GRID_CELL_HEIGHT
    } else {
        theme::ROW_HEIGHT
    };
    ex.page_rows = ((body.height() / row_height) as usize)
        .saturating_sub(1)
        .max(1);
    if let Some((role, index, double)) = click {
        ex.click_with(role, index, mods);
        if double {
            ex.open();
        }
    }
    zones
}

/// The list view: the current folder in one wide column under a header
/// strip, with the preview at the right when there is room.
fn list_layout(body: Rect, show_preview: bool, header: bool) -> ColumnsLayout {
    let list_min = 2.0 * theme::MIN_COLUMN_WIDTH;
    let preview_width = (body.width() * 0.34).max(theme::MIN_PREVIEW_WIDTH);
    let preview = (show_preview && body.width() - preview_width >= list_min)
        .then(|| Rect::from_min_max(pos2(body.right() - preview_width, body.top()), body.max));
    let right = preview.map_or(body.right(), |p| p.left());
    let rows = Rect::from_min_max(
        pos2(
            body.left(),
            body.top()
                + if header {
                    theme::LIST_HEADER_HEIGHT
                } else {
                    0.0
                },
        ),
        pos2(right, body.bottom()),
    );
    ColumnsLayout {
        columns: vec![(ColumnRole::Current, rows)],
        preview,
    }
}

/// Column titles over the list; clicking one sorts by it.
fn list_header(ui: &mut Ui, ex: &mut Explorer, rows: Rect) {
    use ferrite_core::entry::SortKey;
    let strip = Rect::from_min_max(
        pos2(rows.left(), rows.top() - theme::LIST_HEADER_HEIGHT),
        pos2(rows.right(), rows.top()),
    );
    let painter = ui.painter().clone();
    painter.rect_filled(strip, 0.0, theme::bar());
    painter.hline(strip.x_range(), strip.bottom() - 0.5, theme::divider());
    let pill = strip.shrink2(vec2(theme::ROW_PILL_INSET_X, 0.0));
    let name_left = pill.left() + 14.0 + theme::ROW_ICON_SIZE + 12.0;
    let right = pill.right() - 22.0 - 6.0;
    let shown = detail_columns_shown(right - name_left);
    let sort = ex.sort();
    let font = theme::mono_font(theme::DETAIL_FONT_SIZE);
    let cy = strip.center().y;
    let mut titles: Vec<(Rect, &str, SortKey)> = Vec::new();
    let mut x = right;
    for i in (0..4).rev().filter(|&i| shown[i]) {
        let (title, key) = [
            ("Size", SortKey::Size),
            ("%", SortKey::Size),
            ("Items", SortKey::Size),
            ("Modified", SortKey::Modified),
        ][i];
        let width = DETAIL_COLUMNS[i].0;
        titles.push((
            Rect::from_min_max(pos2(x - width + 4.0, strip.top()), pos2(x, strip.bottom())),
            title,
            key,
        ));
        x -= width;
    }
    titles.push((
        Rect::from_min_max(pos2(name_left, strip.top()), pos2(x, strip.bottom())),
        "Name",
        SortKey::Name,
    ));
    for (rect, title, key) in titles {
        let response = ui
            .interact(rect, ui.id().with(("list_header", title)), Sense::click())
            .on_hover_text(format!("Sort by {}", title.to_lowercase()));
        let active = sort.key == key && title != "%" && title != "Items";
        let color = if active || response.hovered() {
            theme::text()
        } else {
            theme::text_dim()
        };
        let (pos, align) = if title == "Name" {
            (pos2(rect.left(), cy), egui::Align2::LEFT_CENTER)
        } else {
            (pos2(rect.right(), cy), egui::Align2::RIGHT_CENTER)
        };
        let text = painter.text(pos, align, title, font.clone(), color);
        if active {
            // A small arrow for the direction.
            let x = if title == "Name" {
                text.right() + 8.0
            } else {
                text.left() - 8.0
            };
            let d = if sort.descending { 1.0 } else { -1.0 };
            painter.add(egui::Shape::convex_polygon(
                vec![
                    pos2(x - 3.5, cy - 2.0 * d),
                    pos2(x + 3.5, cy - 2.0 * d),
                    pos2(x, cy + 2.5 * d),
                ],
                theme::ember(),
                Stroke::NONE,
            ));
        }
        if response.clicked() {
            ex.header_sort = Some(key);
        }
    }
    if ex.group != GroupBy::None {
        painter.text(
            pos2(name_left + 70.0, cy),
            egui::Align2::LEFT_CENTER,
            format!("grouped by {}", ex.group.title()),
            font,
            theme::with_opacity(theme::ember(), 0.9),
        );
    }
}

/// A group title row in the list.
fn group_header(ui: &mut Ui, label: &str) {
    let (rect, _) = ui.allocate_exact_size(
        vec2(ui.available_width(), theme::ROW_HEIGHT),
        Sense::hover(),
    );
    let left = rect.left() + theme::ROW_PILL_INSET_X + 14.0;
    let y = rect.bottom() - 14.0;
    let text = ui.painter().text(
        pos2(left, y),
        egui::Align2::LEFT_BOTTOM,
        label,
        theme::ui_bold_font(theme::STATUS_FONT_SIZE),
        theme::ember(),
    );
    ui.painter().hline(
        (text.right() + 12.0)..=(rect.right() - theme::ROW_PILL_INSET_X - 6.0),
        text.center().y,
        theme::divider(),
    );
}

/// Dragging in the empty space under the current column's rows draws a
/// box that picks the rows it touches (Ctrl adds to the picks).
/// Returns where the empty space was right-clicked, for the folder menu.
fn selection_box(
    ui: &mut Ui,
    ex: &mut Explorer,
    column: Rect,
    mods: egui::Modifiers,
) -> Option<Pos2> {
    let rows_bottom = ex
        .visible
        .iter()
        .filter(|r| r.role == ColumnRole::Current)
        .map(|r| r.rect.bottom())
        .fold(column.top(), f32::max);
    let empty = Rect::from_min_max(pos2(column.left(), rows_bottom), column.max);
    if empty.height() >= 4.0 {
        let response = ui.interact(
            empty,
            ui.id().with("ferrite_box_select"),
            Sense::click_and_drag(),
        );
        if response.drag_started() {
            ex.box_start = response.interact_pointer_pos();
        }
        if response.clicked() && !mods.command {
            ex.select_none();
        }
        if response.secondary_clicked() {
            return response.interact_pointer_pos();
        }
    }
    let start = ex.box_start?;
    let (pointer, down) = ui.input(|i| (i.pointer.interact_pos(), i.pointer.primary_down()));
    let pointer = pointer?;
    let area = Rect::from_two_pos(start, pointer).intersect(column);
    ex.pick_in_box(area, mods.command);
    ui.painter().rect(
        area,
        4,
        theme::ember().gamma_multiply(0.12),
        Stroke::new(1.0, theme::ember()),
        egui::StrokeKind::Inside,
    );
    if !down {
        ex.box_start = None;
    }
    None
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

/// Pointer gestures that started on a row this frame.
#[derive(Default)]
struct Gestures {
    /// A drag began on this row.
    drag_start: Option<(ColumnRole, usize)>,
    /// This row was right-clicked at this position.
    menu: Option<(ColumnRole, usize, Pos2)>,
}

/// One column. Returns `(row, double_clicked)` when a row was clicked.
fn column_view(
    ui: &mut Ui,
    rect: Rect,
    column: &mut Column,
    role: ColumnRole,
    info: &RowInfo,
    visible: &mut Vec<VisibleRow>,
    gestures: &mut Gestures,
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
    let groups = info.groups;
    if std::mem::take(&mut column.scroll_to_selected)
        && let Some(sel) = column.selected
        && let Some(offset) = scroll_into_view(
            groups.map_or(sel, |g| g.row_of(sel)),
            theme::ROW_HEIGHT,
            column.scroll_offset,
            rect.height(),
        )
    {
        area = area.vertical_scroll_offset(offset);
    }

    let selected = column.selected;
    let entries = &column.entries;
    let dir = column.dir.as_deref();
    let total = info.sizes.map_or(0, DirSizes::total);
    let count = groups.map_or(entries.len(), Groups::rows);
    let output = area.show_rows(&mut ui, theme::ROW_HEIGHT, count, |ui, rows| {
        let mut clicked = None;
        for r in rows {
            let i = match groups.map_or(Slot::Entry(r), |g| g.at(r)) {
                Slot::Entry(i) => i,
                Slot::Header(k) => {
                    group_header(ui, groups.map_or("", |g| g.label(k)));
                    continue;
                }
            };
            let style = if selected == Some(i) {
                RowStyle::Selected
            } else if info.visual.as_ref().is_some_and(|r| r.contains(&i))
                || info.picked.is_some_and(|p| p.contains(&entries[i].name))
            {
                RowStyle::InRange
            } else {
                RowStyle::Plain
            };
            let entry = &entries[i];
            let size = if entry.is_dir() {
                info.sizes.and_then(|s| s.get(&entry.name))
            } else {
                Some(entry.size)
            };
            let share = info
                .sizes
                .filter(|_| total > 0)
                .map(|_| (size.unwrap_or(0) as f64 / total as f64).min(1.0) as f32);
            let extra = RowExtra {
                dir,
                diff: info.diffs.and_then(|d| d.get(&entry.name).copied()),
                hide_extension: info.hide_extensions,
                filter: column.filter(),
                badge: match (info.git, dir) {
                    (Some(git), Some(dir)) => git.badge(&dir.join(&entry.name)),
                    _ => None,
                },
                tags: match dir {
                    Some(dir) if !info.tags.is_empty() => {
                        tag_colors(info.tags, &dir.join(&entry.name))
                    }
                    _ => [None; 3],
                },
                share: share.filter(|_| info.bars),
                details: info.details.map(|today| Details {
                    size,
                    share,
                    items: info
                        .sizes
                        .filter(|_| entry.is_dir())
                        .and_then(|s| s.items_in(&entry.name)),
                    modified: entry.modified.and_then(|m| {
                        m.duration_since(std::time::UNIX_EPOCH)
                            .ok()
                            .map(|d| d.as_secs() as i64)
                    }),
                    today,
                }),
            };
            let (rect, click, dragged, secondary) = row(ui, entry, style, role, extra);
            if dragged {
                gestures.drag_start = Some((role, i));
            }
            if let Some(pos) = secondary {
                gestures.menu = Some((role, i, pos));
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

/// What the grid writes back besides clicks: its thumbnails and how many
/// cells fit in a row (for Up and Down).
struct Cells<'a> {
    thumbs: &'a mut crate::thumbs::Thumbs,
    cols: &'a mut usize,
}

/// The current folder as a grid of thumbnails, virtualized by rows of cells.
fn grid_view(
    ui: &mut Ui,
    rect: Rect,
    column: &mut Column,
    info: &RowInfo,
    cells: Cells,
    visible: &mut Vec<VisibleRow>,
    gestures: &mut Gestures,
) -> Option<(usize, bool)> {
    let mut ui = ui.new_child(UiBuilder::new().max_rect(rect));
    ui.set_clip_rect(rect.intersect(ui.clip_rect()));
    ui.spacing_mut().item_spacing = Vec2::ZERO;
    if column.entries.is_empty() {
        column_placeholder(&ui, rect, &column.status);
        return None;
    }
    // Room for the scroll bar on the right.
    let width = rect.width() - 8.0;
    let cols = ((width / theme::GRID_CELL_MIN_WIDTH) as usize).max(1);
    *cells.cols = cols;
    let cell_width = width / cols as f32;
    let rows = column.entries.len().div_ceil(cols);

    let mut area = ScrollArea::vertical()
        .id_salt(("ferrite_grid", column.dir.as_deref()))
        .auto_shrink(false);
    if std::mem::take(&mut column.scroll_to_selected)
        && let Some(sel) = column.selected
        && let Some(offset) = scroll_into_view(
            sel / cols,
            theme::GRID_CELL_HEIGHT,
            column.scroll_offset,
            rect.height(),
        )
    {
        area = area.vertical_scroll_offset(offset);
    }
    let selected = column.selected;
    let entries = &column.entries;
    let dir = column.dir.as_deref();
    let thumbs = cells.thumbs;
    let output = area.show_rows(&mut ui, theme::GRID_CELL_HEIGHT, rows, |ui, range| {
        let mut clicked = None;
        for r in range {
            let (line, _) = ui.allocate_exact_size(
                vec2(ui.available_width(), theme::GRID_CELL_HEIGHT),
                Sense::hover(),
            );
            for c in 0..cols {
                let i = r * cols + c;
                let Some(entry) = entries.get(i) else {
                    break;
                };
                let cell = Rect::from_min_size(
                    pos2(line.left() + c as f32 * cell_width, line.top()),
                    vec2(cell_width, theme::GRID_CELL_HEIGHT),
                );
                let style = if selected == Some(i) {
                    RowStyle::Selected
                } else if info.visual.as_ref().is_some_and(|v| v.contains(&i))
                    || info.picked.is_some_and(|p| p.contains(&entry.name))
                {
                    RowStyle::InRange
                } else {
                    RowStyle::Plain
                };
                let texture = match dir {
                    Some(dir)
                        if !entry.is_dir() && crate::thumbs::is_thumbnailable(&entry.name) =>
                    {
                        thumbs
                            .get(ui.ctx(), &dir.join(&entry.name), entry.modified, entry.size)
                            .map(|t| (t.id(), t.size_vec2()))
                    }
                    _ => None,
                };
                let badge = match (info.git, dir) {
                    (Some(git), Some(dir)) => git.badge(&dir.join(&entry.name)),
                    _ => None,
                };
                let path = dir
                    .filter(|_| crate::sys_icons::enabled())
                    .map(|d| d.join(&entry.name));
                let look = CellLook {
                    texture,
                    path: path.as_deref(),
                };
                let response = grid_cell(ui, cell, i, entry, style, look, badge);
                if response.drag_started() {
                    gestures.drag_start = Some((ColumnRole::Current, i));
                }
                if response.secondary_clicked()
                    && let Some(pos) = response.interact_pointer_pos()
                {
                    gestures.menu = Some((ColumnRole::Current, i, pos));
                }
                if ui.clip_rect().contains(cell.center()) {
                    visible.push(VisibleRow {
                        role: ColumnRole::Current,
                        index: i,
                        rect: cell,
                        is_dir: entry.is_dir(),
                    });
                }
                if response.double_clicked() {
                    clicked = Some((i, true));
                } else if response.clicked() {
                    clicked = Some((i, false));
                }
            }
        }
        clicked
    });
    column.scroll_offset = output.state.offset.y;
    output.inner
}

/// What a grid cell shows: a thumbnail, or the icon of the file at `path`.
struct CellLook<'a> {
    texture: Option<(egui::TextureId, Vec2)>,
    path: Option<&'a Path>,
}

/// One grid cell: the thumbnail (or a large icon) above the name.
fn grid_cell(
    ui: &mut Ui,
    cell: Rect,
    index: usize,
    entry: &Entry,
    style: RowStyle,
    look: CellLook<'_>,
    badge: Option<Badge>,
) -> egui::Response {
    let CellLook { texture, path } = look;
    let response = ui.interact(
        cell,
        ui.id().with(("grid_cell", index)),
        Sense::click_and_drag(),
    );
    let selected = style == RowStyle::Selected;
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            true,
            selected,
            row_label(&entry.name, entry.is_dir(), badge),
        )
    });
    let pill = cell.shrink(6.0);
    let mut painter = ui.painter().clone();
    let fill = match style {
        RowStyle::Selected => Some(theme::selection()),
        RowStyle::InRange => Some(theme::visual_range_fill()),
        RowStyle::Plain if response.hovered() => Some(theme::hover_fill()),
        RowStyle::Plain => None,
    };
    if let Some(fill) = fill {
        painter.rect_filled(pill, theme::ROW_RADIUS, fill);
    }
    if badge == Some(Badge::Ignored) && !selected {
        painter.multiply_opacity(theme::GIT_IGNORED_OPACITY);
    }
    let picture = Rect::from_min_max(
        pill.min + vec2(8.0, 8.0),
        pos2(pill.right() - 8.0, pill.bottom() - theme::GRID_NAME_HEIGHT),
    );
    match texture {
        Some((id, size)) => {
            let scale = (picture.width() / size.x).min(picture.height() / size.y);
            let shown = Rect::from_center_size(picture.center(), size * scale);
            painter.rect_filled(picture, theme::ROW_RADIUS, theme::sunk());
            painter.image(
                id,
                shown,
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }
        None => {
            let icon = Rect::from_center_size(picture.center(), Vec2::splat(theme::GRID_ICON_SIZE));
            paint_icon(&painter, icon, entry, path);
        }
    }
    let color = if entry.hidden && !selected {
        theme::text_dim()
    } else {
        theme::text()
    };
    let job = single_line(
        entry.name.clone(),
        theme::ui_font(theme::DETAIL_FONT_SIZE),
        color,
        pill.width() - 12.0,
    );
    let galley = painter.layout_job(job);
    let name_y = pill.bottom() - theme::GRID_NAME_HEIGHT / 2.0;
    let pos = pos2(
        pill.center().x - galley.size().x / 2.0,
        name_y - galley.size().y / 2.0,
    );
    let elided = galley.elided;
    painter.galley(pos, galley, color);
    if let Some((letter, color)) = badge.and_then(badge_style) {
        let galley = painter.layout_no_wrap(
            letter.to_owned(),
            theme::mono_medium_font(theme::BADGE_FONT_SIZE),
            color,
        );
        painter.galley(pill.min + vec2(10.0, 8.0), galley, color);
    }
    if elided {
        response.on_hover_text(&entry.name)
    } else {
        response
    }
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
    /// Differences from the other pane (current column only).
    diffs: Option<&'a std::collections::HashMap<String, Diff>>,
    /// The VISUAL range (current column only).
    visual: Option<std::ops::RangeInclusive<usize>>,
    /// Names picked with the mouse or Ctrl+A (current column only).
    picked: Option<&'a std::collections::HashSet<String>>,
    git: Option<&'a RepoStatus>,
    tags: &'a Tags,
    /// Sizes of the column's children, for size bars and details.
    sizes: Option<&'a DirSizes>,
    /// Draw size bars (sizes may be here for the details alone).
    bars: bool,
    /// Detail columns, with the start of today for short dates.
    details: Option<i64>,
    hide_extensions: bool,
    /// Group headers between the rows (list view).
    groups: Option<&'a Groups>,
}

/// Per-row extras: a git badge and the share of the parent's size.
#[derive(Clone, Copy, Default)]
struct RowExtra<'a> {
    /// The row's folder (for system icons).
    dir: Option<&'a Path>,
    /// Draw the name without its extension.
    hide_extension: bool,
    /// Type-to-filter query: its matches are drawn in peach.
    filter: Option<&'a NameFilter>,
    badge: Option<Badge>,
    share: Option<f32>,
    /// Colors of the row's tags (drawn as dots), up to three.
    tags: [Option<egui::Color32>; 3],
    /// How the row differs from the other pane.
    diff: Option<Diff>,
    /// Detail columns to draw right of the name.
    details: Option<Details>,
}

/// Values of one row's detail columns.
#[derive(Clone, Copy)]
struct Details {
    size: Option<u64>,
    share: Option<f32>,
    items: Option<u64>,
    modified: Option<i64>,
    today: i64,
}

/// Detail columns as `(width, priority)` in display order: Size, %, Items,
/// Modified. Lower priority numbers stay longest as the column narrows.
const DETAIL_COLUMNS: [(f32, u8); 4] = [(72.0, 0), (44.0, 2), (64.0, 3), (88.0, 1)];
/// Room the name keeps before detail columns start dropping out.
const DETAIL_NAME_MIN: f32 = 110.0;

/// Which detail columns fit in `room` pixels (in display order).
fn detail_columns_shown(room: f32) -> [bool; 4] {
    let mut shown = [false; 4];
    let mut left = room - DETAIL_NAME_MIN;
    for priority in 0..4u8 {
        if let Some(i) = DETAIL_COLUMNS.iter().position(|c| c.1 == priority) {
            let width = DETAIL_COLUMNS[i].0;
            if width > left {
                break;
            }
            left -= width;
            shown[i] = true;
        }
    }
    shown
}

/// Paints the detail columns ending at `right`; returns the width used.
fn paint_details(
    painter: &Painter,
    right: f32,
    room: f32,
    y: f32,
    d: Details,
    selected: bool,
) -> f32 {
    let shown = detail_columns_shown(room);
    let texts = [
        d.size.map(ferrite_core::format::format_size),
        d.share.map(|s| format!("{:.0}%", s * 100.0)),
        d.items
            .map(|n| ferrite_core::format::group_thousands(n as usize)),
        d.modified
            .map(|m| ferrite_core::time::short_time(m, d.today)),
    ];
    let color = if selected {
        theme::text()
    } else {
        theme::text_dim()
    };
    let font = theme::mono_font(theme::DETAIL_FONT_SIZE);
    let mut x = right;
    let mut used = 0.0;
    for i in (0..4).rev().filter(|&i| shown[i]) {
        let text = texts[i].clone().unwrap_or_else(|| "—".to_owned());
        let galley = painter.layout_no_wrap(text, font.clone(), color);
        painter.galley(
            pos2(x - galley.size().x, y - galley.size().y / 2.0),
            galley,
            color,
        );
        x -= DETAIL_COLUMNS[i].0;
        used += DETAIL_COLUMNS[i].0;
    }
    used
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowStyle {
    Selected,
    /// Inside the VISUAL range but not the cursor row.
    InRange,
    Plain,
}

/// What a screen reader says for a row: "notes.md, MD file, modified".
fn row_label(name: &str, is_dir: bool, badge: Option<Badge>) -> String {
    let kind = if is_dir {
        "folder".to_owned()
    } else {
        match std::path::Path::new(name).extension() {
            Some(ext) => format!("{} file", ext.to_string_lossy().to_uppercase()),
            None => "file".to_owned(),
        }
    };
    let git = match badge {
        Some(Badge::Added) => ", added",
        Some(Badge::Modified) => ", modified",
        Some(Badge::Ignored) => ", ignored by git",
        None => "",
    };
    format!("{name}, {kind}{git}")
}

/// One 52 px row. Returns its rect, `Some(double_clicked)` when clicked, and
/// whether a drag started on it.
fn row(
    ui: &mut Ui,
    entry: &Entry,
    style: RowStyle,
    role: ColumnRole,
    extra: RowExtra<'_>,
) -> (Rect, Option<bool>, bool, Option<Pos2>) {
    let selected = style == RowStyle::Selected;
    let (rect, response) = ui.allocate_exact_size(
        vec2(ui.available_width(), theme::ROW_HEIGHT),
        Sense::click_and_drag(),
    );
    // Screen readers hear the name, the type and the git status.
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            true,
            selected,
            row_label(&entry.name, entry.is_dir(), extra.badge),
        )
    });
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
    let path = extra
        .dir
        .filter(|_| crate::sys_icons::enabled())
        .map(|d| d.join(&entry.name));
    paint_icon(painter, icon, entry, path.as_deref());

    let name_left = icon.right() + 12.0;
    let mut chevron_space = if entry.is_dir() { 22.0 } else { 12.0 };
    if let Some(details) = extra.details {
        // Same right edge on every row, so the columns line up.
        chevron_space = 22.0;
        let right = pill.right() - chevron_space - 6.0;
        chevron_space += 6.0
            + paint_details(
                painter,
                right,
                right - name_left,
                pill.center().y,
                details,
                selected,
            );
    }
    let diff = extra.diff.map(diff_style);
    if let Some((letter, color)) = diff.or_else(|| extra.badge.and_then(badge_style)) {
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
    for color in extra.tags.iter().flatten() {
        let r = 4.0;
        let x = pill.right() - chevron_space - 4.0 - r;
        painter.circle_filled(pos2(x, pill.center().y), r, *color);
        if selected {
            painter.circle_stroke(
                pos2(x, pill.center().y),
                r,
                egui::Stroke::new(1.0, theme::text()),
            );
        }
        chevron_space += 2.0 * r + 4.0;
    }
    let color = if entry.hidden && !selected {
        theme::text_dim()
    } else {
        theme::text()
    };
    let shown = if extra.hide_extension && !entry.is_dir() {
        without_extension(&entry.name)
    } else {
        &entry.name
    };
    let font = theme::ui_font(theme::ROW_FONT_SIZE);
    let width = pill.right() - chevron_space - name_left;
    let job = match extra.filter {
        Some(filter) => {
            let matched = filter.positions(shown);
            crate::finder::highlighted(shown, &matched, font, width, selected)
        }
        None => single_line(shown.to_owned(), font, color, width),
    };
    let galley = painter.layout_job(job);
    let elided = galley.elided;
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
    let dragged = response.drag_started();
    let secondary = response
        .secondary_clicked()
        .then(|| response.interact_pointer_pos())
        .flatten();
    if elided {
        // The name is cut short: show all of it on hover.
        response.on_hover_text(&entry.name);
    }
    (rect, click, dragged, secondary)
}

/// `report.pdf` → `report`; dotfiles and names without a dot stay whole.
fn without_extension(name: &str) -> &str {
    match name.rfind('.') {
        Some(i) if i > 0 => &name[..i],
        _ => name,
    }
}

/// Colors of the tags on `path` that the theme defines.
fn tag_colors(tags: &Tags, path: &std::path::Path) -> [Option<egui::Color32>; 3] {
    let mut out = [None; 3];
    for (slot, color) in out
        .iter_mut()
        .zip(tags.of(path).filter_map(theme::tag_color))
    {
        *slot = Some(color);
    }
    out
}

/// Mark and color for a difference from the other pane: `+` only here,
/// `↑` newer, `↓` older, `~` different.
pub fn diff_style(diff: Diff) -> (&'static str, egui::Color32) {
    match diff {
        Diff::OnlyHere => ("+", theme::teal()),
        Diff::Newer => ("↑", theme::success()),
        Diff::Older => ("↓", theme::git_modified()),
        Diff::Different => ("~", theme::peach()),
    }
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
pub(crate) fn drop_target(zones: &[DropZone], pointer: Pos2) -> Option<&DropZone> {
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
    let Some(drag) = &mut ex.drag else { return };
    drag.hover_dir = target.map(|z| z.dir.clone());
    paint_drag(&ctx, pointer, &drag.paths, target, copy);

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

/// Outlines the folder row the files would land in and says by the pointer
/// what dropping them does.
pub(crate) fn paint_drag(
    ctx: &egui::Context,
    pointer: Pos2,
    paths: &[PathBuf],
    target: Option<&DropZone>,
    copy: bool,
) {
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
    let what = match paths {
        [one] => one
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        many => format_count(many.len(), "item", "items"),
    };
    let verb = if copy { "Copy" } else { "Move" };
    let label = match target.map(|z| &z.dir) {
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

/// The entry's icon: for files at `path`, the system's icon when that is on
/// and loaded, else the themed one.
pub(crate) fn paint_icon(painter: &Painter, rect: Rect, entry: &Entry, path: Option<&Path>) {
    let system = match (entry.kind, path) {
        (EntryKind::File, Some(path)) => crate::sys_icons::texture(painter.ctx(), path),
        _ => None,
    };
    match entry.kind {
        EntryKind::Dir => paint_folder(painter, rect),
        EntryKind::File if let Some(texture) = system => {
            let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            painter.image(texture, rect, uv, egui::Color32::WHITE);
        }
        EntryKind::File => paint_file(painter, rect, theme::file()),
        EntryKind::BrokenLink => paint_file(painter, rect, theme::git_ignored()),
    }
    if entry.is_symlink {
        paint_link_badge(painter, rect);
    }
    paint_cloud_badge(painter, rect, entry.cloud);
}

/// Lower-right corner: a cloud for online-only files, a check for files
/// kept on this device (OneDrive and other cloud providers).
fn paint_cloud_badge(painter: &Painter, rect: Rect, cloud: ferrite_core::cloud::Cloud) {
    use ferrite_core::cloud::Cloud;
    let r = rect.width() * 0.3;
    let center = pos2(rect.right() - r * 0.4, rect.bottom() - r * 0.5);
    match cloud {
        Cloud::None => {}
        Cloud::OnlineOnly => {
            painter.circle_filled(center, r, theme::panel());
            let color = theme::text();
            let s = r * 0.32;
            painter.circle_filled(center + vec2(-s, s * 0.4), s * 0.9, color);
            painter.circle_filled(center + vec2(s * 0.2, -s * 0.2), s * 1.15, color);
            painter.circle_filled(center + vec2(s * 1.1, s * 0.5), s * 0.75, color);
            painter.rect_filled(
                Rect::from_min_max(center + vec2(-s, s * 0.4), center + vec2(s * 1.1, s * 1.25)),
                0.0,
                color,
            );
        }
        Cloud::Pinned => {
            painter.circle_filled(center, r, theme::success());
            let stroke = Stroke::new((r * 0.25).max(1.0), theme::panel());
            let a = r * 0.45;
            painter.line(
                vec![
                    center + vec2(-a, 0.0),
                    center + vec2(-a * 0.2, a * 0.7),
                    center + vec2(a, -a * 0.6),
                ],
                stroke,
            );
        }
    }
}

/// A small arrow in the icon's lower-left corner: a link or junction.
fn paint_link_badge(painter: &Painter, rect: Rect) {
    let r = rect.width() * 0.3;
    let center = pos2(rect.left() + r * 0.6, rect.bottom() - r * 0.6);
    painter.circle_filled(center, r, theme::panel());
    let stroke = Stroke::new((r * 0.28).max(1.0), theme::text());
    let a = r * 0.45;
    let from = center + vec2(-a, a);
    let to = center + vec2(a, -a);
    painter.line_segment([from, to], stroke);
    painter.line_segment([to, to + vec2(-a * 1.1, 0.0)], stroke);
    painter.line_segment([to, to + vec2(0.0, a * 1.1)], stroke);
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

    #[test]
    fn rows_are_announced_with_name_type_and_git_status() {
        assert_eq!(row_label("src", true, None), "src, folder");
        assert_eq!(
            row_label("notes.md", false, Some(Badge::Modified)),
            "notes.md, MD file, modified"
        );
        assert_eq!(
            row_label("Makefile", false, Some(Badge::Added)),
            "Makefile, file, added"
        );
    }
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
                system: false,
                is_symlink: false,
                cloud: Default::default(),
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

    #[test]
    fn dragging_a_divider_resizes_its_column_within_limits() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx);
        let mut ex = big_explorer(50);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1240.0, 740.0));
        let frame = |ex: &mut Explorer, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| {
                show(ui, ex, &[]);
            });
        };
        let at = |x: f32| pos2(x, 300.0);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        // The line between the current and the child column is at 620 px.
        let x = 2.0 * theme::COLUMN_WIDTH;
        frame(&mut ex, vec![egui::Event::PointerMoved(at(x))]);
        frame(&mut ex, vec![button(at(x), true)]);
        for step in 1..=4 {
            frame(
                &mut ex,
                vec![egui::Event::PointerMoved(at(x + 10.0 * step as f32))],
            );
        }
        frame(&mut ex, vec![button(at(x + 40.0), false)]);
        frame(&mut ex, vec![]);
        assert_eq!(ex.widths.0[1], theme::COLUMN_WIDTH + 40.0);
        assert_eq!(ex.widths.0[0], theme::COLUMN_WIDTH);
        assert!(ex.widths_changed);

        // Dragging far right stops where the preview keeps its minimum.
        frame(&mut ex, vec![egui::Event::PointerMoved(at(x + 40.0))]);
        frame(&mut ex, vec![button(at(x + 40.0), true)]);
        for step in 1..=6 {
            frame(
                &mut ex,
                vec![egui::Event::PointerMoved(at(x
                    + 40.0
                    + 100.0 * step as f32))],
            );
        }
        frame(&mut ex, vec![button(at(x + 640.0), false)]);
        let max = 1240.0 - theme::MIN_PREVIEW_WIDTH - 2.0 * theme::COLUMN_WIDTH;
        assert_eq!(ex.widths.0[1], max);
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
        // Plain rows, then with the detail columns on.
        for details in [false, true] {
            ex.details = details;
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
            println!("100k rows (details {details}): avg frame {avg:?}, worst {worst:?}");
            assert!(
                ex.current.selected.unwrap() > 100,
                "selection should have moved"
            );
            if !cfg!(debug_assertions) {
                assert!(avg < Duration::from_millis(8), "avg frame {avg:?}");
                assert!(worst < Duration::from_millis(16), "worst frame {worst:?}");
            }
        }
    }

    #[test]
    fn detail_columns_drop_out_as_the_column_narrows() {
        // Size, %, Items, Modified; Size goes last, then Modified.
        assert_eq!(detail_columns_shown(1000.0), [true; 4]);
        assert_eq!(
            detail_columns_shown(110.0 + 72.0 + 88.0 + 44.0),
            [true, true, false, true]
        );
        assert_eq!(
            detail_columns_shown(110.0 + 72.0 + 88.0),
            [true, false, false, true]
        );
        assert_eq!(
            detail_columns_shown(110.0 + 72.0),
            [true, false, false, false]
        );
        assert_eq!(detail_columns_shown(180.0), [false; 4]);
    }

    fn layout(width: f32, preview: bool) -> ColumnsLayout {
        layout_with(width, preview, ColumnWidths::default())
    }

    fn layout_with(width: f32, preview: bool, widths: ColumnWidths) -> ColumnsLayout {
        columns_layout(
            Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 500.0)),
            preview,
            &widths,
        )
    }

    fn widths(l: &ColumnsLayout) -> Vec<f32> {
        l.columns.iter().map(|(_, r)| r.width()).collect()
    }

    #[test]
    fn custom_widths_are_honoured_and_the_preview_takes_the_rest() {
        let l = layout_with(1600.0, true, ColumnWidths([200.0, 500.0, 250.0]));
        assert_eq!(widths(&l), [200.0, 500.0, 250.0]);
        assert_eq!(l.preview.unwrap().width(), 1600.0 - 950.0);
        // Without the preview, columns keep their widths (no stretching).
        let l = layout_with(1600.0, false, ColumnWidths([200.0, 500.0, 250.0]));
        assert_eq!(widths(&l), [200.0, 500.0, 250.0]);
    }

    #[test]
    fn too_wide_columns_shrink_above_the_minimum_in_proportion() {
        let min = theme::MIN_COLUMN_WIDTH;
        let wanted = ColumnWidths([min, min + 300.0, min + 100.0]);
        // Room for the minimums plus 200 px of the 400 px wanted above them.
        let room = 3.0 * min + 200.0;
        let l = layout_with(room + theme::MIN_PREVIEW_WIDTH, true, wanted);
        let got = widths(&l);
        assert!((got[0] - min).abs() < 0.01);
        assert!((got[1] - (min + 150.0)).abs() < 0.01);
        assert!((got[2] - (min + 50.0)).abs() < 0.01);
        assert!((l.preview.unwrap().width() - theme::MIN_PREVIEW_WIDTH).abs() < 0.01);
    }

    #[test]
    fn widths_stay_within_limits() {
        let w = ColumnWidths([10.0, 5000.0, 300.0]).clamped();
        assert_eq!(
            w.0,
            [theme::MIN_COLUMN_WIDTH, theme::MAX_COLUMN_WIDTH, 300.0]
        );
        assert_eq!(
            ColumnWidths([300.0; 3]).scaled(0.5).0,
            [theme::MIN_COLUMN_WIDTH; 3]
        );
    }

    #[test]
    fn columns_use_design_width_when_there_is_room() {
        let l = layout(1400.0, true);
        assert_eq!(l.columns.len(), 3);
        assert_eq!(l.columns[0].1.width(), theme::COLUMN_WIDTH);
        assert_eq!(l.preview.unwrap().left(), 3.0 * theme::COLUMN_WIDTH);
    }

    #[test]
    fn hiding_extensions_keeps_dotfiles_whole() {
        assert_eq!(without_extension("notes.txt"), "notes");
        assert_eq!(without_extension("archive.tar.gz"), "archive.tar");
        assert_eq!(without_extension(".gitignore"), ".gitignore");
        assert_eq!(without_extension("Makefile"), "Makefile");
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
