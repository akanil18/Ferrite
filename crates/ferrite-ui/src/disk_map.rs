//! Disk map: a squarified treemap of the current folder. It follows the
//! explorer, so it updates when sizes are recomputed after changes. The
//! whole tree is drawn nested ([`crate::nested_map`]); until that is ready,
//! and in Changes mode, each block is a direct child. Click a folder to zoom
//! in.
//! A side panel totals the folder by file type; clicking a type highlights
//! its files in the map.

use std::path::{Path, PathBuf};

use egui::{Rect, Sense, Stroke, Ui, pos2, vec2};
use ferrite_core::format::{format_count, format_size};
use ferrite_core::space_history::Snapshot;
use ferrite_core::treemap::squarify;
use ferrite_index::scan::ScanStatus;
use ferrite_index::service::IndexHandle;
use ferrite_index::sizes::{self, TypeTotal};

use crate::explorer::Explorer;
use crate::explorer::view::{paint_file, paint_folder, single_line};
use crate::nested_map::NestedMap;
use crate::theme;

/// More blocks than this are merged into one "N more" block.
const MAX_BLOCKS: usize = 80;
const HEADER: f32 = 44.0;
const PAD: f32 = 12.0;
/// The type panel's width, shown when the map is wide enough.
const PANEL: f32 = 300.0;
const TYPE_ROW: f32 = 30.0;
/// Types listed before "N more".
const MAX_TYPES: usize = 40;

/// The type panel's data and choices.
#[derive(Default)]
pub struct Types {
    /// Totals per extension for `dir`.
    pub dir: Option<PathBuf>,
    pub totals: Vec<TypeTotal>,
    /// `dir` is inside the index (otherwise there are no totals).
    pub covered: bool,
    /// Group by category instead of extension.
    pub by_category: bool,
    /// The highlighted extension or category.
    pub highlight: Option<String>,
    waiting: Option<u64>,
    /// The index changed since `totals` were computed.
    pub stale: bool,
    /// Show what grew or shrank since the last snapshot instead of types.
    pub changes: bool,
    /// The drive scan, while one runs or its results are kept.
    pub scan: Option<ScanStatus>,
}

impl Types {
    /// Asks the index again when the folder changed or files did.
    pub fn refresh(&mut self, index: &mut IndexHandle, dir: &Path) {
        if self.waiting.is_some() || (self.dir.as_deref() == Some(dir) && !self.stale) {
            return;
        }
        if self.dir.as_deref() != Some(dir) {
            self.highlight = None;
            self.totals.clear();
            self.dir = Some(dir.to_path_buf());
        }
        self.stale = false;
        self.waiting = Some(index.types(dir));
    }

    pub fn receive(&mut self, id: u64, dir: PathBuf, totals: Vec<TypeTotal>, covered: bool) {
        if self.waiting != Some(id) {
            return;
        }
        self.waiting = None;
        if self.dir.as_ref() == Some(&dir) {
            self.totals = totals;
            self.covered = covered;
        }
    }

    /// The rows shown: per extension or per category.
    pub fn rows(&self) -> Vec<TypeTotal> {
        if self.by_category {
            sizes::by_category(&self.totals)
        } else {
            self.totals.clone()
        }
    }

    /// The key a file name falls under in the current grouping.
    pub fn key_of(&self, name: &str) -> String {
        let ext = sizes::extension(name);
        if self.by_category {
            sizes::category(&ext).to_owned()
        } else {
            ext
        }
    }

    /// Clears the highlight; false when there was none.
    pub fn clear_highlight(&mut self) -> bool {
        self.highlight.take().is_some()
    }
}

/// "(no extension)", ".mp4" or a category name.
fn type_label(key: &str, by_category: bool) -> String {
    match (by_category, key) {
        (true, _) => key.to_owned(),
        (false, "") => "(no extension)".to_owned(),
        (false, ext) => format!(".{ext}"),
    }
}

pub enum Outcome {
    None,
    /// A folder block was clicked: show its contents.
    Open(PathBuf),
    /// A file block was clicked: select it in the explorer.
    Reveal(PathBuf),
}

/// One block before layout.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub name: String,
    pub size: u64,
    pub is_dir: bool,
    /// Merged small items; not clickable.
    pub rest: usize,
    /// A folder still being measured (its size may grow).
    pub measuring: bool,
}

/// The blocks for the explorer's current folder, biggest first, or `None`
/// while sizes are not known yet.
pub fn blocks(ex: &Explorer) -> Option<Vec<Block>> {
    let sizes = ex.current_sizes()?;
    let mut blocks: Vec<Block> = ex
        .current
        .entries
        .iter()
        .map(|e| Block {
            size: if e.is_dir() {
                sizes.get(&e.name).unwrap_or(0)
            } else {
                sizes.get(&e.name).unwrap_or(e.size)
            },
            name: e.name.clone(),
            is_dir: e.is_dir(),
            rest: 0,
            measuring: sizes.measuring.contains(&e.name),
        })
        .filter(|b| b.size > 0)
        .collect();
    blocks.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
    if blocks.len() > MAX_BLOCKS {
        let tail = blocks.split_off(MAX_BLOCKS - 1);
        blocks.push(Block {
            name: format!("{} more", tail.len()),
            size: tail.iter().map(|b| b.size).sum(),
            is_dir: false,
            rest: tail.len(),
            measuring: tail.iter().any(|b| b.measuring),
        });
    }
    Some(blocks)
}

/// Draws the map into `rect`. `index_on` says sizes can come at all.
/// Blocks show as soon as the index's totals arrive; folders still being
/// measured fill in as they finish.
/// What the map compares with in its Changes mode: a snapshot of the same
/// folder, and now (both Unix seconds).
pub struct Baseline<'a> {
    pub snapshot: Option<&'a Snapshot>,
    pub now: i64,
}

pub fn show(
    ui: &mut Ui,
    rect: Rect,
    ex: &Explorer,
    index_on: bool,
    types: &mut Types,
    nested: &mut NestedMap,
    baseline: &Baseline,
) -> Outcome {
    let sizes = ex.current_sizes();
    let measuring = sizes.map_or(index_on, |s| !s.complete);
    let pending = sizes.map_or(0, |s| s.measuring.len());
    let painter = ui.painter().clone();
    painter.rect_filled(rect, 0, theme::sunk());
    let blocks = blocks(ex);
    let total: u64 = blocks.iter().flatten().map(|b| b.size).sum();

    let scan = types.scan.as_ref().filter(|s| {
        ex.current
            .dir
            .as_ref()
            .is_some_and(|d| d.starts_with(&s.root))
    });
    // The nested map includes hidden items, the plain blocks don't.
    let shown = match nested.total(ex) {
        Some(all) if !types.changes => all,
        _ => total,
    };
    let state = match (&blocks, pending) {
        _ if scan.is_some_and(|s| !s.done) => scan.map(scanning).unwrap_or_default(),
        (Some(_), 0) if !measuring => format!(" · {}", format_size(shown)),
        (Some(_), 0) => format!(" · {} so far · measuring…", format_size(shown)),
        (Some(_), n) => format!(
            " · {} so far · measuring {}…",
            format_size(shown),
            format_count(n, "folder", "folders")
        ),
        (None, _) => String::new(),
    };
    if let Some(dir) = title_bar(ui, rect, ex.current.dir.as_deref(), &state) {
        return Outcome::Open(dir);
    }

    let mut area = Rect::from_min_max(
        pos2(rect.left() + PAD, rect.top() + HEADER),
        pos2(rect.right() - PAD, rect.bottom() - PAD),
    );
    let colors = if area.width() > PANEL * 2.5 {
        let panel = Rect::from_min_max(pos2(area.right() - PANEL, area.top()), area.max);
        area.max.x = panel.left() - PAD;
        type_panel(ui, panel, types, ex, baseline)
    } else {
        Vec::new()
    };
    let Some(blocks) = blocks.filter(|b| !b.is_empty()) else {
        let text = if measuring {
            "Measuring…"
        } else if sizes.is_some() {
            "Nothing here takes up space"
        } else {
            "The disk map needs the file index, which is off"
        };
        painter.text(
            area.min + vec2(4.0, 12.0),
            egui::Align2::LEFT_TOP,
            text,
            theme::ui_font(theme::STATUS_FONT_SIZE),
            theme::text_dim(),
        );
        return Outcome::None;
    };

    if !types.changes && nested.prepare(ex, area) {
        return nested.show(ui, area, types);
    }

    let sizes: Vec<u64> = blocks.iter().map(|b| b.size).collect();
    let rects = squarify(
        &sizes,
        [area.left(), area.top(), area.width(), area.height()],
    );
    let mut outcome = Outcome::None;
    for (i, (block, [x, y, w, h])) in blocks.iter().zip(rects).enumerate() {
        let cell = Rect::from_min_size(pos2(x, y), vec2(w, h)).shrink(2.0);
        if cell.width() < 2.0 || cell.height() < 2.0 {
            continue;
        }
        let share = block.size as f32 / total.max(1) as f32;
        let response = ui.interact(cell, ui.id().with(("disk_block", i)), Sense::click());
        let base = baseline.snapshot.filter(|_| types.changes);
        let fill = match &types.highlight {
            None if base.is_some() && block.rest == 0 => {
                let before = base.and_then(|b| b.sizes.get(&block.name)).copied();
                change_fill(before, block.size, share)
            }
            None => theme::disk_block(share),
            Some(key) if !block.is_dir && block.rest == 0 && &types.key_of(&block.name) == key => {
                let color = colors
                    .iter()
                    .find(|(k, _)| k == key)
                    .map_or_else(theme::ember, |(_, c)| *c);
                theme::with_opacity(color, 0.85)
            }
            Some(_) => theme::disk_block(share).gamma_multiply(0.3),
        };
        painter.rect_filled(cell, 6, fill);
        if response.hovered() && block.rest == 0 {
            painter.rect_stroke(
                cell,
                6,
                Stroke::new(1.5, theme::ember()),
                egui::StrokeKind::Inside,
            );
        }
        paint_label(&painter, cell, block);
        if response.clicked()
            && block.rest == 0
            && let Some(dir) = &ex.current.dir
        {
            let path = dir.join(&block.name);
            outcome = if block.is_dir {
                Outcome::Open(path)
            } else {
                Outcome::Reveal(path)
            };
        }
    }
    outcome
}

/// " · 312 GB so far · 512,034 files · 14 s · 12 folders without access".
fn scanning(s: &ScanStatus) -> String {
    let mut text = format!(
        " · scanning: {}, {}, {} s",
        format_size(s.bytes),
        format_count(s.files as usize, "file", "files"),
        s.elapsed.as_secs()
    );
    if s.denied > 0 {
        let folders = format_count(s.denied as usize, "folder", "folders");
        text.push_str(&format!(", {folders} without access"));
    }
    text
}

/// The folders shown in the title, outermost first: `dir` and up to three
/// above it.
fn crumbs(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = dir
        .ancestors()
        .take(4)
        .map(|p| {
            let name = p.file_name().map_or_else(
                || p.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            );
            (name, p.to_path_buf())
        })
        .collect();
    out.reverse();
    out
}

/// "Disk map · projects / ferrite · 1.2 GB". Returns the folder clicked.
fn title_bar(ui: &Ui, rect: Rect, dir: Option<&Path>, state: &str) -> Option<PathBuf> {
    let painter = ui.painter();
    let y = rect.top() + HEADER / 2.0;
    let mut x = rect.left() + PAD + 4.0;
    let font = theme::mono_font(theme::STATUS_FONT_SIZE);
    let mut put = |text: &str, color| {
        let r = painter.text(
            pos2(x, y),
            egui::Align2::LEFT_CENTER,
            text,
            font.clone(),
            color,
        );
        x = r.right();
        r
    };
    put("Disk map · ", theme::text_dim());
    let crumbs = dir.map(crumbs).unwrap_or_default();
    let mut clicked = None;
    for (i, (name, path)) in crumbs.iter().enumerate() {
        if i + 1 == crumbs.len() {
            put(name, theme::ember());
            break;
        }
        let place = put(name, theme::text_dim());
        let id = ui.id().with(("disk_map_crumb", i));
        let response = ui.interact(place.expand2(vec2(2.0, 6.0)), id, Sense::click());
        if response.hovered() {
            painter.hline(
                place.x_range(),
                place.bottom(),
                Stroke::new(1.0, theme::text_dim()),
            );
        }
        if response.clicked() {
            clicked = Some(path.clone());
        }
        put(" / ", theme::text_dim());
    }
    put(state, theme::ember());
    clicked
}

/// A block's color in Changes mode: peach when it grew (stronger for more
/// growth), teal when it shrank, dim when unchanged.
fn change_fill(before: Option<u64>, now: u64, share: f32) -> egui::Color32 {
    let before = before.unwrap_or(0);
    if now == before {
        return theme::disk_block(share).gamma_multiply(0.3);
    }
    let rel = (now.abs_diff(before) as f32 / now.max(before).max(1) as f32).clamp(0.0, 1.0);
    let alpha = 0.35 + 0.5 * rel.sqrt();
    if now > before {
        theme::with_opacity(theme::peach(), alpha)
    } else {
        theme::with_opacity(theme::teal(), alpha)
    }
}

/// "+12.4 MB" / "−3.0 KB".
pub fn signed_size(delta: i128) -> String {
    let size = format_size(delta.unsigned_abs().min(u128::from(u64::MAX)) as u64);
    if delta >= 0 {
        format!("+{size}")
    } else {
        format!("\u{2212}{size}")
    }
}

/// "today", "yesterday", "5 days ago".
fn ago(secs: i64) -> String {
    match secs / 86_400 {
        0 => "earlier today".to_owned(),
        1 => "yesterday".to_owned(),
        n => format!("{n} days ago"),
    }
}

/// The Changes list: what grew or shrank since the snapshot.
fn changes_panel(ui: &mut Ui, list_top: f32, panel: Rect, ex: &Explorer, baseline: &Baseline) {
    let painter = ui.painter().clone();
    let small = theme::mono_font(theme::BADGE_FONT_SIZE + 0.5);
    let (Some(base), Some(sizes)) = (baseline.snapshot, ex.current_sizes()) else {
        let text = "No earlier snapshot of this folder yet. Ferrite saves one a day for folders you open here; come back later to see what grew.";
        let galley = painter.layout(
            text.to_owned(),
            theme::ui_font(theme::STATUS_FONT_SIZE),
            theme::text_dim(),
            panel.width() - 24.0,
        );
        painter.galley(
            pos2(panel.left() + 12.0, list_top + 6.0),
            galley,
            theme::text_dim(),
        );
        return;
    };
    let changes = ferrite_core::space_history::changes(base, &sizes.children);
    let net: i128 = changes.iter().map(|c| c.delta()).sum();
    painter.text(
        pos2(panel.left() + 12.0, list_top + 4.0),
        egui::Align2::LEFT_TOP,
        format!(
            "{} since {}",
            signed_size(net),
            ago(baseline.now - base.time)
        ),
        theme::ui_bold_font(theme::STATUS_FONT_SIZE),
        if net >= 0 {
            theme::peach()
        } else {
            theme::teal()
        },
    );
    let top = list_top + 30.0;
    if changes.is_empty() {
        painter.text(
            pos2(panel.left() + 12.0, top + 4.0),
            egui::Align2::LEFT_TOP,
            "Nothing changed size",
            theme::ui_font(theme::STATUS_FONT_SIZE),
            theme::text_dim(),
        );
        return;
    }
    let fit = ((panel.bottom() - top - 8.0) / TYPE_ROW).floor().max(0.0) as usize;
    for (i, c) in changes.iter().take(fit.min(MAX_TYPES)).enumerate() {
        let row = Rect::from_min_size(
            pos2(panel.left() + 6.0, top + i as f32 * TYPE_ROW),
            vec2(panel.width() - 12.0, TYPE_ROW),
        );
        let color = if c.delta() > 0 {
            theme::peach()
        } else {
            theme::teal()
        };
        let note = match (c.before, c.after) {
            (None, _) => " (new)",
            (_, None) => " (gone)",
            _ => "",
        };
        let label = single_line(
            format!("{}{note}", c.name),
            theme::ui_font(theme::STATUS_FONT_SIZE),
            theme::text(),
            150.0,
        );
        let galley = painter.layout_job(label);
        painter.galley(
            pos2(row.left() + 8.0, row.center().y - galley.size().y / 2.0),
            galley,
            theme::text(),
        );
        painter.text(
            pos2(row.right() - 8.0, row.center().y),
            egui::Align2::RIGHT_CENTER,
            signed_size(c.delta()),
            small.clone(),
            color,
        );
    }
}

/// The per-type list: a grouping switch, then one row per type with its
/// color, size, share and file count. Clicking a row toggles its
/// highlight. Returns each listed key with its color.
fn type_panel(
    ui: &mut Ui,
    panel: Rect,
    types: &mut Types,
    ex: &Explorer,
    baseline: &Baseline,
) -> Vec<(String, egui::Color32)> {
    let painter = ui.painter().clone();
    painter.rect_filled(panel, 10, theme::panel());
    let small = theme::mono_font(theme::BADGE_FONT_SIZE + 0.5);
    let mut x = panel.left() + 12.0;
    let top = panel.top() + 10.0;
    for (label, category, changes) in [
        ("By extension", false, false),
        ("By category", true, false),
        ("Changes", false, true),
    ] {
        let on = types.changes == changes && (changes || types.by_category == category);
        let galley = painter.layout_no_wrap(
            label.to_owned(),
            small.clone(),
            if on {
                theme::ember()
            } else {
                theme::text_dim()
            },
        );
        let chip = Rect::from_min_size(pos2(x, top), galley.size() + vec2(16.0, 8.0));
        if on {
            painter.rect_filled(chip, 8, theme::with_opacity(theme::ember(), 0.18));
        }
        painter.galley(chip.min + vec2(8.0, 4.0), galley, theme::text());
        let id = ui.id().with(("type_group", category, changes));
        if ui.interact(chip, id, Sense::click()).clicked() && !on {
            types.changes = changes;
            if !changes {
                types.by_category = category;
            }
            types.highlight = None;
        }
        x = chip.right() + 6.0;
    }
    if types.changes {
        changes_panel(ui, top + 34.0, panel, ex, baseline);
        return Vec::new();
    }
    let rows = types.rows();
    let list_top = top + 34.0;
    if rows.is_empty() {
        let text = if types.covered || types.dir.is_none() {
            "Counting file types…"
        } else {
            "File types need this folder in the index"
        };
        painter.text(
            pos2(panel.left() + 12.0, list_top + 6.0),
            egui::Align2::LEFT_TOP,
            text,
            theme::ui_font(theme::STATUS_FONT_SIZE),
            theme::text_dim(),
        );
        return Vec::new();
    }
    let total: u64 = rows.iter().map(|t| t.size).sum();
    let fit = (((panel.bottom() - list_top - 8.0) / TYPE_ROW).floor() as usize).min(MAX_TYPES);
    let shown = rows
        .len()
        .min(fit.saturating_sub(usize::from(rows.len() > fit)));
    let mut colors = Vec::new();
    for (i, t) in rows.iter().take(shown).enumerate() {
        let row = Rect::from_min_size(
            pos2(panel.left() + 6.0, list_top + i as f32 * TYPE_ROW),
            vec2(panel.width() - 12.0, TYPE_ROW),
        );
        let color = theme::category_color(if types.by_category {
            &t.key
        } else {
            sizes::category(&t.key)
        });
        colors.push((t.key.clone(), color));
        let response = ui.interact(row, ui.id().with(("type_row", i)), Sense::click());
        let lit = types.highlight.as_ref() == Some(&t.key);
        if lit {
            painter.rect_filled(row, 8, theme::selection());
        } else if response.hovered() {
            painter.rect_filled(row, 8, theme::hover_fill());
        }
        if response.clicked() {
            types.highlight = if lit { None } else { Some(t.key.clone()) };
        }
        let swatch =
            Rect::from_center_size(pos2(row.left() + 14.0, row.center().y), vec2(12.0, 12.0));
        painter.rect_filled(swatch, 3, color);
        let label = single_line(
            type_label(&t.key, types.by_category),
            theme::ui_font(theme::STATUS_FONT_SIZE),
            theme::text(),
            110.0,
        );
        let galley = painter.layout_job(label);
        painter.galley(
            pos2(row.left() + 28.0, row.center().y - galley.size().y / 2.0),
            galley,
            theme::text(),
        );
        let share = t.size as f64 * 100.0 / total.max(1) as f64;
        painter.text(
            pos2(row.right() - 8.0, row.center().y),
            egui::Align2::RIGHT_CENTER,
            format!("{}  {share:>4.1}%  {:>6}", format_size(t.size), t.files),
            small.clone(),
            if lit {
                theme::text()
            } else {
                theme::text_dim()
            },
        );
    }
    if rows.len() > shown {
        painter.text(
            pos2(
                panel.left() + 34.0,
                list_top + shown as f32 * TYPE_ROW + TYPE_ROW / 2.0,
            ),
            egui::Align2::LEFT_CENTER,
            format!("{} more", rows.len() - shown),
            small,
            theme::text_dim(),
        );
    }
    colors
}

/// Icon, name and size, as much as fits.
fn paint_label(painter: &egui::Painter, cell: Rect, block: &Block) {
    if cell.width() < 44.0 || cell.height() < 26.0 {
        return;
    }
    let mut left = cell.left() + 10.0;
    let top = cell.top() + 8.0;
    if cell.width() > 90.0 {
        let icon = Rect::from_min_size(pos2(left, top + 1.0), vec2(16.0, 16.0));
        if block.is_dir {
            paint_folder(painter, icon);
        } else if block.rest == 0 {
            paint_file(painter, icon, theme::file());
        }
        left += 24.0;
    }
    let width = cell.right() - 8.0 - left;
    let job = single_line(
        block.name.clone(),
        theme::ui_font(theme::STATUS_FONT_SIZE + 1.0),
        theme::text(),
        width,
    );
    let galley = painter.layout_job(job);
    painter.galley(pos2(left, top), galley, theme::text());
    if cell.height() >= 48.0 {
        let size = format_size(block.size);
        let job = single_line(
            if block.measuring {
                format!("{size}…")
            } else {
                size
            },
            theme::mono_font(theme::BADGE_FONT_SIZE + 0.5),
            theme::text_dim(),
            width,
        );
        let galley = painter.layout_job(job);
        painter.galley(pos2(left, top + 20.0), galley, theme::text_dim());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workers::Workers;
    use ferrite_index::sizes::DirSizes;
    use std::sync::Arc;

    #[test]
    fn blocks_use_index_sizes_and_merge_the_tail() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("big")).unwrap();
        for i in 0..100 {
            std::fs::write(tmp.path().join(format!("f{i:03}.txt")), [0u8; 10]).unwrap();
        }
        let mut ex = Explorer::new(Workers::new(|| {}), tmp.path().to_path_buf());
        ex.settle();
        assert!(blocks(&ex).is_none(), "no sizes yet");

        let mut children: std::collections::HashMap<String, u64> =
            (0..100).map(|i| (format!("f{i:03}.txt"), 10)).collect();
        children.insert("big".into(), 5000);
        ex.sizes = Some(Arc::new(DirSizes {
            dir: tmp.path().to_path_buf(),
            children,
            measuring: ["big".to_owned()].into(),
            ..Default::default()
        }));
        let blocks = blocks(&ex).unwrap();
        assert_eq!(blocks.len(), MAX_BLOCKS);
        assert_eq!((blocks[0].name.as_str(), blocks[0].is_dir), ("big", true));
        assert!(blocks[0].measuring && !blocks[1].measuring);
        let last = blocks.last().unwrap();
        assert_eq!(last.rest, 22);
        assert_eq!(last.size, 220);
        assert_eq!(blocks.iter().map(|b| b.size).sum::<u64>(), 6000);
    }

    #[test]
    fn scan_progress_reads_well() {
        let mut status = ScanStatus {
            files: 1,
            bytes: 2048,
            elapsed: std::time::Duration::from_secs(14),
            ..ScanStatus::default()
        };
        assert_eq!(scanning(&status), " · scanning: 2.0 KB, 1 file, 14 s");
        status.denied = 3;
        assert!(scanning(&status).ends_with(", 3 folders without access"));
    }

    #[test]
    fn title_lists_the_folders_above() {
        let names =
            |p: &str| -> Vec<String> { crumbs(Path::new(p)).into_iter().map(|c| c.0).collect() };
        assert_eq!(names("/a/b/c/d/e"), ["b", "c", "d", "e"]);
        assert_eq!(names("/a"), ["/", "a"]);
        assert_eq!(crumbs(Path::new("/a/b"))[1].1, Path::new("/a"));
    }

    #[test]
    fn types_group_label_and_highlight() {
        let mut types = Types {
            dir: Some(PathBuf::from("/r")),
            totals: vec![
                TypeTotal {
                    key: "mp4".into(),
                    size: 100,
                    files: 2,
                },
                TypeTotal {
                    key: "".into(),
                    size: 5,
                    files: 1,
                },
            ],
            covered: true,
            ..Default::default()
        };
        assert_eq!(types.key_of("Clip.MP4"), "mp4");
        assert_eq!(type_label("", false), "(no extension)");
        assert_eq!(type_label("mp4", false), ".mp4");
        types.by_category = true;
        assert_eq!(types.key_of("Clip.MP4"), "Video");
        let rows = types.rows();
        assert_eq!(rows[0].key, "Video");
        assert_eq!(rows[1].key, "Other");
        types.highlight = Some("Video".into());
        assert!(types.clear_highlight());
        assert!(!types.clear_highlight());
    }
}
