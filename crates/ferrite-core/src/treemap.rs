//! Squarified treemap layout (Bruls, Huizing, van Wijk): blocks whose area
//! is proportional to size, kept as close to square as possible.

use crate::layout::Area;
use crate::size_tree::Node;

/// Lays out `sizes` (largest first for the best shapes) inside `area`.
/// Returns one rectangle per size, in the same order. Zero sizes get empty
/// rectangles.
pub fn squarify(sizes: &[u64], area: Area) -> Vec<Area> {
    let [x, y, w, h] = area;
    let total: f64 = sizes.iter().map(|&s| s as f64).sum();
    let mut out = vec![[x, y, 0.0, 0.0]; sizes.len()];
    if total <= 0.0 || w <= 0.0 || h <= 0.0 {
        return out;
    }
    let scale = f64::from(w) * f64::from(h) / total;
    let items: Vec<(usize, f64)> = sizes
        .iter()
        .enumerate()
        .filter(|(_, s)| **s > 0)
        .map(|(i, &s)| (i, s as f64 * scale))
        .collect();

    let mut rect = [f64::from(x), f64::from(y), f64::from(w), f64::from(h)];
    let mut row: Vec<(usize, f64)> = Vec::new();
    let mut shape = Row::default();
    for item in items {
        let side = rect[2].min(rect[3]);
        let with = shape.with(item.1);
        if row.is_empty() || with.worst(side) <= shape.worst(side) {
            shape = with;
        } else {
            place_row(&row, &mut rect, &mut out);
            row.clear();
            shape = Row::default().with(item.1);
        }
        row.push(item);
    }
    place_row(&row, &mut rect, &mut out);
    out
}

/// What a row's aspect ratios depend on, kept up to date as it grows.
#[derive(Clone, Copy)]
struct Row {
    sum: f64,
    min: f64,
    max: f64,
}

impl Default for Row {
    fn default() -> Self {
        Self {
            sum: 0.0,
            min: f64::MAX,
            max: 0.0,
        }
    }
}

impl Row {
    fn with(self, area: f64) -> Self {
        Self {
            sum: self.sum + area,
            min: self.min.min(area),
            max: self.max.max(area),
        }
    }

    /// The worst aspect ratio if laid along a side of length `side`.
    fn worst(self, side: f64) -> f64 {
        if self.sum <= 0.0 || self.min <= 0.0 {
            return f64::MAX;
        }
        let (side2, sum2) = (side * side, self.sum * self.sum);
        (side2 * self.max / sum2).max(sum2 / (side2 * self.min))
    }
}

/// Places `row` along the shorter side of `rect` and shrinks `rect`.
fn place_row(row: &[(usize, f64)], rect: &mut [f64; 4], out: &mut [Area]) {
    let sum: f64 = row.iter().map(|r| r.1).sum();
    if row.is_empty() || sum <= 0.0 {
        return;
    }
    let [x, y, w, h] = *rect;
    if w >= h {
        // A column on the left, items stacked top to bottom.
        let col_w = sum / h;
        let mut cy = y;
        for &(i, a) in row {
            let ih = a / col_w;
            out[i] = [x as f32, cy as f32, col_w as f32, ih as f32];
            cy += ih;
        }
        *rect = [x + col_w, y, (w - col_w).max(0.0), h];
    } else {
        // A row on top, items left to right.
        let row_h = sum / w;
        let mut cx = x;
        for &(i, a) in row {
            let iw = a / row_h;
            out[i] = [cx as f32, y as f32, iw as f32, row_h as f32];
            cx += iw;
        }
        *rect = [x, y + row_h, w, (h - row_h).max(0.0)];
    }
}

/// Height of the strip with a folder's name in the nested map.
pub const FOLDER_HEADER: f32 = 18.0;
/// Frame around a folder's contents.
const FOLDER_FRAME: f32 = 2.0;
/// Blocks smaller than this (each side, in points) are merged.
const MIN_SIDE: f32 = 4.0;
/// Folders narrower or lower than this are drawn as one block.
const MIN_FOLDER: f32 = 12.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellKind {
    File,
    /// `header`: there is room for its name above its contents.
    Folder {
        header: bool,
    },
    /// This many items too small to draw one by one.
    Merged(usize),
    /// Space in this many folders that could not be read.
    Locked(usize),
}

/// One block of the nested map. Parents come before their contents.
#[derive(Clone, Debug, PartialEq)]
pub struct Cell {
    /// Index of the folder block it is in; `None` at the top level.
    pub parent: Option<u32>,
    pub name: Box<str>,
    pub size: u64,
    pub depth: u16,
    pub kind: CellKind,
    pub rect: Area,
}

/// Lays out everything below `root` in `area`, folders inside folders,
/// down to blocks of a few points.
pub fn nested(root: &Node, area: Area) -> Vec<Cell> {
    let mut out = Vec::new();
    fill(root, area, None, 0, &mut out);
    out
}

fn fill(node: &Node, area: Area, parent: Option<u32>, depth: u16, out: &mut Vec<Cell>) {
    let space = f64::from(area[2]) * f64::from(area[3]);
    if node.size == 0 || space <= 0.0 {
        return;
    }
    let smallest = f64::from(MIN_SIDE * MIN_SIDE) * node.size as f64 / space;
    let shown = node
        .children
        .partition_point(|c| c.size > 0 && c.size as f64 >= smallest);
    let (shown, tiny) = node.children.split_at(shown);
    let mut sizes: Vec<u64> = shown.iter().map(|c| c.size).collect();
    // The merged block goes last, whatever its size.
    let merged = tiny.len() + node.merged.0;
    sizes.push(tiny.iter().map(|c| c.size).sum::<u64>() + node.merged.1);
    let rects = squarify(&sizes, area);
    for (child, rect) in shown.iter().zip(&rects) {
        let [x, y, w, h] = *rect;
        let roomy = w >= MIN_FOLDER && h >= MIN_FOLDER;
        let header = w >= 60.0 && h >= FOLDER_HEADER * 2.5;
        let id = out.len() as u32;
        out.push(Cell {
            parent,
            name: child.name.clone(),
            size: child.size,
            depth,
            kind: if child.locked > 0 {
                CellKind::Locked(child.locked)
            } else if child.is_dir {
                CellKind::Folder { header }
            } else {
                CellKind::File
            },
            rect: *rect,
        });
        if child.is_dir && roomy {
            let top = if header { FOLDER_HEADER } else { FOLDER_FRAME };
            let inner = [
                x + FOLDER_FRAME,
                y + top,
                w - 2.0 * FOLDER_FRAME,
                h - top - FOLDER_FRAME,
            ];
            fill(child, inner, Some(id), depth.saturating_add(1), out);
        }
    }
    if let (Some(&size), Some(&rect)) = (sizes.last(), rects.last())
        && size > 0
    {
        out.push(Cell {
            parent,
            name: "".into(),
            size,
            depth,
            kind: CellKind::Merged(merged),
            rect,
        });
    }
}

/// The deepest block at a point.
pub fn cell_at(cells: &[Cell], x: f32, y: f32) -> Option<usize> {
    cells.iter().rposition(|c| {
        let [cx, cy, w, h] = c.rect;
        x >= cx && x < cx + w && y >= cy && y < cy + h
    })
}

/// The names leading to block `i`, outermost first.
pub fn names(cells: &[Cell], i: usize) -> Vec<&str> {
    let mut out = Vec::new();
    let mut at = Some(i);
    while let Some(cell) = at.and_then(|i| cells.get(i)) {
        out.push(&*cell.name);
        at = cell.parent.map(|p| p as usize);
    }
    out.reverse();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(a: &Area) -> f32 {
        a[2] * a[3]
    }

    fn overlap(a: &Area, b: &Area) -> f32 {
        let w = (a[0] + a[2]).min(b[0] + b[2]) - a[0].max(b[0]);
        let h = (a[1] + a[3]).min(b[1] + b[3]) - a[1].max(b[1]);
        w.max(0.0) * h.max(0.0)
    }

    #[test]
    fn areas_are_proportional_and_fill_the_space() {
        let sizes = [600, 300, 200, 100, 50, 25, 25];
        let bounds = [10.0, 20.0, 400.0, 300.0];
        let rects = squarify(&sizes, bounds);
        let total: u64 = sizes.iter().sum();
        let mut sum = 0.0;
        for (r, &s) in rects.iter().zip(&sizes) {
            let want = 400.0 * 300.0 * s as f32 / total as f32;
            assert!((area(r) - want).abs() < 0.5, "{r:?} should be {want}");
            assert!(r[0] >= 9.99 && r[1] >= 19.99);
            assert!(r[0] + r[2] <= 410.01 && r[1] + r[3] <= 320.01, "{r:?}");
            sum += area(r);
        }
        assert!((sum - 120_000.0).abs() < 1.0);
        for (i, a) in rects.iter().enumerate() {
            for b in &rects[i + 1..] {
                assert!(overlap(a, b) < 0.01, "{a:?} overlaps {b:?}");
            }
        }
    }

    #[test]
    fn equal_sizes_in_a_square_become_squares() {
        let rects = squarify(&[1, 1, 1, 1], [0.0, 0.0, 100.0, 100.0]);
        for r in rects {
            assert!(
                (r[2] - 50.0).abs() < 0.01 && (r[3] - 50.0).abs() < 0.01,
                "{r:?}"
            );
        }
    }

    #[test]
    fn shapes_stay_reasonably_square() {
        let sizes: Vec<u64> = (1..=40).rev().map(|i| i * 10).collect();
        let rects = squarify(&sizes, [0.0, 0.0, 800.0, 500.0]);
        let worst = rects
            .iter()
            .map(|r| (r[2] / r[3]).max(r[3] / r[2]))
            .fold(0.0_f32, f32::max);
        assert!(worst < 6.0, "worst aspect {worst}");
    }

    #[test]
    fn empty_and_zero_sizes() {
        assert!(squarify(&[], [0.0, 0.0, 10.0, 10.0]).is_empty());
        let rects = squarify(&[0, 5, 0], [0.0, 0.0, 10.0, 10.0]);
        assert_eq!(area(&rects[0]), 0.0);
        assert!((area(&rects[1]) - 100.0).abs() < 0.01);
        assert_eq!(squarify(&[0, 0], [0.0, 0.0, 10.0, 10.0])[1][2], 0.0);
    }

    #[test]
    fn nested_blocks_stay_inside_their_folder() {
        let files: Vec<(String, u64)> = (0..400)
            .map(|i| (format!("d{}/s{}/f{i}", i % 7, i % 3), 10 + i))
            .collect();
        let files = files.iter().map(|(p, s)| (p.as_str(), *s)).collect();
        let tree = Node::from_files("r", files);
        let cells = nested(&tree, [0.0, 0.0, 1200.0, 800.0]);
        assert!(cells.len() > 400, "{}", cells.len());
        for (i, c) in cells.iter().enumerate() {
            let Some(p) = c.parent else { continue };
            assert!((p as usize) < i, "parents come first");
            let p = &cells[p as usize];
            assert_eq!(c.depth, p.depth + 1);
            assert!(matches!(p.kind, CellKind::Folder { .. }));
            assert!(c.rect[0] >= p.rect[0] && c.rect[1] >= p.rect[1]);
            assert!(c.rect[0] + c.rect[2] <= p.rect[0] + p.rect[2] + 0.1);
            assert!(c.rect[1] + c.rect[3] <= p.rect[1] + p.rect[3] + 0.1);
        }
    }

    #[test]
    fn a_big_file_deep_down_is_found_by_position() {
        let mut files = vec![("a/b/c/d/e/movie.mkv", 1_000_000)];
        files.extend([("a/x", 10_000), ("notes", 1), ("y", 1), ("z/deep", 200_000)]);
        let cells = nested(&Node::from_files("r", files), [0.0, 0.0, 800.0, 600.0]);
        let movie = cells.iter().position(|c| &*c.name == "movie.mkv").unwrap();
        let [x, y, w, h] = cells[movie].rect;
        assert!(w * h > 800.0 * 600.0 * 0.5);
        assert_eq!(cell_at(&cells, x + w / 2.0, y + h / 2.0), Some(movie));
        assert_eq!(names(&cells, movie), ["a", "b", "c", "d", "e", "movie.mkv"]);
        assert_eq!(cell_at(&cells, -1.0, 5.0), None);
        let merged = cells
            .iter()
            .find(|c| c.parent.is_none() && c.name.is_empty());
        assert_eq!(
            merged.map(|c| (c.kind, c.size)),
            Some((CellKind::Merged(2), 2))
        );
    }

    #[test]
    fn many_equal_files_become_one_block() {
        let names: Vec<String> = (0..200_000).map(|i| format!("f{i}")).collect();
        let files = names.iter().map(|n| (n.as_str(), 5)).collect();
        let cells = nested(&Node::from_files("r", files), [0.0, 0.0, 1000.0, 700.0]);
        assert_eq!(cells.len(), 1);
        assert_eq!(cells[0].kind, CellKind::Merged(200_000));
    }
}
