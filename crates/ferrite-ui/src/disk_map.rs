//! Disk map: a squarified treemap of the current folder. Each block is a
//! child, sized by how much it holds; click a folder to zoom in. It follows
//! the explorer, so it updates when sizes are recomputed after changes.

use std::path::PathBuf;

use egui::{Rect, Sense, Stroke, Ui, pos2, vec2};
use ferrite_core::format::{format_count, format_size};
use ferrite_core::treemap::squarify;

use crate::explorer::Explorer;
use crate::explorer::view::{paint_file, paint_folder, single_line};
use crate::theme;

/// More blocks than this are merged into one "N more" block.
const MAX_BLOCKS: usize = 80;
const HEADER: f32 = 44.0;
const PAD: f32 = 12.0;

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
pub fn show(ui: &mut Ui, rect: Rect, ex: &Explorer, index_on: bool) -> Outcome {
    let sizes = ex.current_sizes();
    let measuring = sizes.map_or(index_on, |s| !s.complete);
    let pending = sizes.map_or(0, |s| s.measuring.len());
    let painter = ui.painter().clone();
    painter.rect_filled(rect, 0, theme::sunk());
    let blocks = blocks(ex);
    let total: u64 = blocks.iter().flatten().map(|b| b.size).sum();

    let name = ex
        .current
        .dir
        .as_deref()
        .and_then(|d| d.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let title = match (&blocks, pending) {
        (Some(_), 0) if !measuring => format!("Disk map · {name} · {}", format_size(total)),
        (Some(_), 0) => format!(
            "Disk map · {name} · {} so far · measuring…",
            format_size(total)
        ),
        (Some(_), n) => format!(
            "Disk map · {name} · {} so far · measuring {}…",
            format_size(total),
            format_count(n, "folder", "folders")
        ),
        (None, _) => format!("Disk map · {name}"),
    };
    let font = theme::mono_font(theme::STATUS_FONT_SIZE);
    painter.text(
        pos2(rect.left() + PAD + 4.0, rect.top() + HEADER / 2.0),
        egui::Align2::LEFT_CENTER,
        title,
        font.clone(),
        theme::ember(),
    );

    let area = Rect::from_min_max(
        pos2(rect.left() + PAD, rect.top() + HEADER),
        pos2(rect.right() - PAD, rect.bottom() - PAD),
    );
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
        painter.rect_filled(cell, 6, theme::disk_block(share));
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
}
