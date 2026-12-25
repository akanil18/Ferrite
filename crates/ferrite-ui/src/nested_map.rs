//! The nested part of the disk map: every folder drawn inside its parent,
//! files colored by type, so one huge file five folders down stands out.
//! The index service sends the size tree, a worker lays it out, and the
//! blocks are kept as one mesh, so a frame only paints it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Color32, Mesh, Pos2, Rect, Sense, Stroke, Ui, pos2, vec2};
use ferrite_core::format::{format_count, format_size};
use ferrite_core::jobs::JobHandle;
use ferrite_core::size_tree::Node;
use ferrite_core::treemap::{self, Cell, CellKind, FOLDER_HEADER};
use ferrite_index::service::IndexHandle;
use ferrite_index::sizes::{self, DirSizes};

use crate::disk_map::{Outcome, Types};
use crate::explorer::Explorer;
use crate::explorer::view::single_line;
use crate::theme;
use crate::workers::{Command, Event, Workers};

/// Least time between two trees of the same folder. Trees that take long
/// (walks) wait ten times as long as they took.
const REFRESH_INTERVAL: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 2000 });
/// Smallest blocks with a label.
const LABEL_SIZE: egui::Vec2 = vec2(56.0, 20.0);

#[derive(Default)]
pub struct NestedMap {
    /// The folder the tree is for (or asked for).
    dir: Option<PathBuf>,
    tree: Option<Arc<Node>>,
    /// Part of the tree was read from the disk, not from the index.
    walked: bool,
    elapsed: Duration,
    waiting: Option<u64>,
    asked_at: Option<Instant>,
    /// The sizes the tree goes with; other sizes mean it is out of date.
    sizes: Option<Arc<DirSizes>>,
    outdated: bool,
    layout: Layout,
}

#[derive(Default)]
struct Layout {
    workers: Option<Workers>,
    job: Option<JobHandle>,
    /// What was last sent to the worker.
    asked: Option<(Arc<Node>, egui::Vec2)>,
    cells: Vec<Cell>,
    size: egui::Vec2,
    painted: Option<Painted>,
}

/// The mesh, and everything it depends on.
struct Painted {
    area: Rect,
    palette: theme::Palette,
    highlight: Option<String>,
    mesh: Arc<Mesh>,
    /// Blocks with room for a label.
    labels: Vec<u32>,
}

impl NestedMap {
    /// It holds or waits for a tree.
    pub fn is_open(&self) -> bool {
        self.dir.is_some()
    }

    /// The index's files changed.
    pub fn index_changed(&mut self) {
        self.outdated |= !self.walked;
    }

    /// Asks the index for the tree when the folder or its sizes changed.
    pub fn refresh(&mut self, index: &mut IndexHandle, ex: &Explorer) {
        let Some(dir) = ex.current.dir.as_deref() else {
            return;
        };
        if self.dir.as_deref() != Some(dir) {
            let workers = self.layout.workers.take();
            *self = Self {
                dir: Some(dir.to_path_buf()),
                layout: Layout {
                    workers,
                    ..Layout::default()
                },
                ..Self::default()
            };
            self.ask(index, dir);
            return;
        }
        self.compare_sizes(ex);
        let wait = REFRESH_INTERVAL.max(self.elapsed * 10);
        if self.outdated
            && self.waiting.is_none()
            && self.asked_at.is_none_or(|at| at.elapsed() >= wait)
        {
            self.ask(index, dir);
        }
    }

    fn ask(&mut self, index: &mut IndexHandle, dir: &Path) {
        self.outdated = false;
        self.waiting = Some(index.tree(dir));
        self.asked_at = Some(Instant::now());
    }

    fn compare_sizes(&mut self, ex: &Explorer) {
        let Some(sizes) = ex
            .sizes
            .as_ref()
            .filter(|s| s.complete && Some(&s.dir) == self.dir.as_ref())
        else {
            return;
        };
        match &self.sizes {
            Some(seen) if Arc::ptr_eq(seen, sizes) => return,
            Some(seen) => self.outdated |= seen.children != sizes.children,
            // The first sizes come in while the tree is being built.
            None => {}
        }
        self.sizes = Some(Arc::clone(sizes));
    }

    pub fn receive(&mut self, id: u64, tree: Arc<Node>, elapsed: Duration, walked: bool) {
        if self.waiting != Some(id) {
            return;
        }
        self.waiting = None;
        self.tree = Some(tree);
        self.elapsed = elapsed;
        self.walked = walked;
    }

    /// Bytes in everything the map of this folder shows, hidden items too.
    pub fn total(&self, ex: &Explorer) -> Option<u64> {
        let tree = self.tree.as_ref().filter(|_| self.dir == ex.current.dir)?;
        let unread = tree.children.iter().filter(|c| c.locked > 0);
        Some(tree.size - unread.map(|c| c.size).sum::<u64>())
    }

    /// Lays the tree out for `area` if needed; true when there are blocks
    /// to draw (perhaps of the previous layout, stretched).
    pub fn prepare(&mut self, ex: &Explorer, area: Rect) -> bool {
        let tree = self
            .tree
            .as_ref()
            .filter(|_| self.dir == ex.current.dir && area.width() > 1.0 && area.height() > 1.0);
        let Some(tree) = tree else { return false };
        self.layout.update(ex, tree, area.size());
        !self.layout.cells.is_empty()
    }

    /// Draws the blocks and handles the pointer. Call after [`Self::prepare`].
    pub fn show(&mut self, ui: &mut Ui, area: Rect, types: &Types) -> Outcome {
        if self.outdated {
            ui.ctx().request_repaint_after(REFRESH_INTERVAL);
        }
        let (Some(dir), Some(tree)) = (&self.dir, &self.tree) else {
            return Outcome::None;
        };
        self.layout.paint(ui, area, types);
        let cells = &self.layout.cells;
        let to_screen = Scale::new(self.layout.size, area);
        let response = ui.interact(area, ui.id().with("nested_map"), Sense::click());
        let hovered = response.hover_pos().and_then(|p| {
            let p = to_screen.back(p);
            treemap::cell_at(cells, p.x, p.y)
        });
        let Some(i) = hovered else {
            return Outcome::None;
        };
        let cell = &cells[i];
        ui.painter().rect_stroke(
            to_screen.rect(cell),
            2,
            Stroke::new(1.5, theme::text()),
            egui::StrokeKind::Inside,
        );
        let path = |i: usize| -> PathBuf {
            let names = treemap::names(cells, i);
            names.iter().fold(dir.clone(), |p, name| p.join(name))
        };
        let folder = || cell.parent.map(|p| path(p as usize));
        let clicked = response.clicked();
        response.on_hover_ui_at_pointer(|ui| {
            let (title, inside) = match cell.kind {
                CellKind::Merged(n) => (
                    format_count(n, "small item", "small items"),
                    folder().unwrap_or_else(|| dir.clone()),
                ),
                CellKind::Locked(n) => (no_access(n), dir.clone()),
                _ => (cell.name.to_string(), path(i)),
            };
            let share = cell.size as f64 * 100.0 / tree.size.max(1) as f64;
            ui.label(title);
            ui.label(
                egui::RichText::new(inside.display().to_string())
                    .font(theme::mono_font(theme::BADGE_FONT_SIZE + 0.5))
                    .color(theme::text_dim()),
            );
            ui.label(format!("{} · {share:.1}%", format_size(cell.size)));
        });
        if !clicked {
            return Outcome::None;
        }
        match cell.kind {
            CellKind::File => Outcome::Reveal(path(i)),
            CellKind::Folder { .. } => Outcome::Open(path(i)),
            CellKind::Locked(_) => Outcome::None,
            CellKind::Merged(_) => folder().map_or(Outcome::None, Outcome::Open),
        }
    }

    #[cfg(test)]
    pub fn cells(&self) -> &[Cell] {
        &self.layout.cells
    }
}

impl Layout {
    fn update(&mut self, ex: &Explorer, tree: &Arc<Node>, size: egui::Vec2) {
        let workers = self.workers.get_or_insert_with(|| ex.workers.sibling());
        while let Some(event) = workers.try_recv() {
            if let (Event::MapLaidOut { job, cells }, Some((_, size))) = (event, &self.asked)
                && self.job.as_ref().is_some_and(|j| j.id() == job)
            {
                self.cells = cells;
                self.size = *size;
                self.painted = None;
            }
        }
        let current = self
            .asked
            .as_ref()
            .is_some_and(|(t, s)| Arc::ptr_eq(t, tree) && *s == size);
        if !current {
            self.asked = Some((Arc::clone(tree), size));
            self.job = Some(workers.submit(Command::LayOutMap {
                tree: Arc::clone(tree),
                width: size.x,
                height: size.y,
            }));
        }
    }

    fn paint(&mut self, ui: &Ui, area: Rect, types: &Types) {
        let palette = theme::palette();
        let key = types.highlight.as_ref();
        let fresh = self
            .painted
            .as_ref()
            .is_some_and(|p| p.area == area && p.palette == palette && p.highlight.as_ref() == key);
        let scale = Scale::new(self.size, area);
        if !fresh {
            let (mesh, labels) = build_mesh(&self.cells, scale, types);
            self.painted = Some(Painted {
                area,
                palette,
                highlight: key.cloned(),
                mesh: Arc::new(mesh),
                labels,
            });
        }
        let Some(painted) = &self.painted else { return };
        let painter = ui.painter();
        painter.add(egui::Shape::Mesh(Arc::clone(&painted.mesh)));
        for &i in &painted.labels {
            let cell = &self.cells[i as usize];
            let rect = scale.rect(cell);
            let text = match cell.kind {
                CellKind::Locked(n) => no_access(n),
                _ => cell.name.to_string(),
            };
            let job = single_line(
                text,
                theme::ui_font(theme::BADGE_FONT_SIZE + 0.5),
                theme::text(),
                rect.width() - 10.0,
            );
            let galley = painter.layout_job(job);
            let y = rect.top() + (FOLDER_HEADER - galley.size().y) / 2.0;
            painter.galley(pos2(rect.left() + 5.0, y), galley, theme::text());
        }
    }
}

/// Label of the block for what a drive scan could not read.
fn no_access(folders: usize) -> String {
    format!("No access: {}", format_count(folders, "folder", "folders"))
}

/// From layout space (origin at zero) to the screen and back.
#[derive(Clone, Copy)]
struct Scale {
    origin: Pos2,
    by: egui::Vec2,
}

impl Scale {
    fn new(size: egui::Vec2, area: Rect) -> Self {
        Self {
            origin: area.min,
            by: area.size() / size.max(vec2(1.0, 1.0)),
        }
    }

    fn rect(self, cell: &Cell) -> Rect {
        let [x, y, w, h] = cell.rect;
        Rect::from_min_size(self.origin + vec2(x, y) * self.by, vec2(w, h) * self.by)
    }

    fn back(self, p: Pos2) -> Pos2 {
        ((p - self.origin) / self.by).to_pos2()
    }
}

/// Every block as two triangles, and which blocks have room for a label.
fn build_mesh(cells: &[Cell], scale: Scale, types: &Types) -> (Mesh, Vec<u32>) {
    let mut mesh = Mesh::default();
    mesh.reserve_vertices(cells.len() * 4);
    mesh.reserve_triangles(cells.len() * 2);
    let mut labels = Vec::new();
    for (i, cell) in cells.iter().enumerate() {
        let rect = scale.rect(cell);
        let (light, dark) = colors(cell, types);
        // A gap to the neighbors, unless that would leave nothing.
        let gap = if rect.width().min(rect.height()) > 3.0 {
            0.5
        } else {
            0.0
        };
        quad(&mut mesh, rect.shrink(gap), light, dark);
        let labelled = match cell.kind {
            CellKind::Folder { header } => header,
            CellKind::File | CellKind::Locked(_) => {
                rect.width() >= LABEL_SIZE.x && rect.height() >= LABEL_SIZE.y
            }
            CellKind::Merged(_) => false,
        };
        if labelled {
            labels.push(i as u32);
        }
    }
    (mesh, labels)
}

/// A block's colors at its top left and bottom right.
fn colors(cell: &Cell, types: &Types) -> (Color32, Color32) {
    match cell.kind {
        CellKind::Folder { .. } => {
            let c = theme::map_folder(cell.depth);
            (c, c)
        }
        CellKind::Merged(_) => {
            let c = theme::map_merged();
            (c, c)
        }
        CellKind::Locked(_) => {
            let c = theme::map_locked();
            (c, c)
        }
        CellKind::File => {
            let category = sizes::category(&sizes::extension(&cell.name));
            let (light, dark) = theme::cushion(theme::category_color(category));
            match &types.highlight {
                Some(key) if *key != types.key_of(&cell.name) => {
                    (light.gamma_multiply(0.25), dark.gamma_multiply(0.25))
                }
                _ => (light, dark),
            }
        }
    }
}

fn quad(mesh: &mut Mesh, rect: Rect, light: Color32, dark: Color32) {
    let first = mesh.vertices.len() as u32;
    let middle = light.lerp_to_gamma(dark, 0.5);
    mesh.colored_vertex(rect.left_top(), light);
    mesh.colored_vertex(rect.right_top(), middle);
    mesh.colored_vertex(rect.right_bottom(), dark);
    mesh.colored_vertex(rect.left_bottom(), middle);
    mesh.add_triangle(first, first + 1, first + 2);
    mesh.add_triangle(first, first + 2, first + 3);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 200,000 files in nested folders: the frame that builds the mesh and
    /// the ones after it, with tessellation. The budget is enforced in
    /// release builds.
    #[test]
    fn nested_map_frame_time_with_200k_files() {
        let names: Vec<String> = (0..200_000)
            .map(|i| format!("d{}/s{}/file{i}.{}", i % 40, i % 25, ["rs", "png"][i % 2]))
            .collect();
        let files = names
            .iter()
            .enumerate()
            .map(|(i, n)| (n.as_str(), 1000 + (i as u64 * 7919) % 90_000))
            .collect();
        let start = Instant::now();
        let mut tree = Node::from_files("", files);
        tree.prune();
        let built = start.elapsed();
        let area = Rect::from_min_size(pos2(10.0, 10.0), vec2(2200.0, 1200.0));
        let start = Instant::now();
        let cells = treemap::nested(&tree, [0.0, 0.0, area.width(), area.height()]);
        println!(
            "tree {built:?}, layout {:?}, {} blocks",
            start.elapsed(),
            cells.len()
        );
        let mut map = NestedMap {
            dir: Some(PathBuf::from("/r")),
            tree: Some(Arc::new(tree)),
            layout: Layout {
                cells,
                size: area.size(),
                ..Layout::default()
            },
            ..NestedMap::default()
        };
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(area.expand(10.0)),
            ..Default::default()
        };
        let mut times = Vec::new();
        for _ in 0..10 {
            let start = Instant::now();
            let out = ctx.run_ui(input.clone(), |ui| {
                map.show(ui, area, &Types::default());
            });
            let _ = ctx.tessellate(out.shapes, out.pixels_per_point);
            times.push(start.elapsed());
        }
        println!("frames {times:?}");
        // The first frames also rasterize the font.
        let worst = times[2..].iter().max().copied().unwrap_or_default();
        if !cfg!(debug_assertions) {
            assert!(worst < crate::perf::BUDGET, "worst frame {worst:?}");
        }
    }

    #[test]
    fn highlighting_a_type_dims_the_others() {
        let cell = |name: &str| Cell {
            parent: None,
            name: name.into(),
            size: 1,
            depth: 0,
            kind: CellKind::File,
            rect: [0.0; 4],
        };
        let mut types = Types::default();
        let normal = colors(&cell("a.png"), &types);
        assert_ne!(normal, colors(&cell("a.rs"), &types));
        types.highlight = Some("png".into());
        assert_eq!(colors(&cell("b.PNG"), &types), normal);
        assert_ne!(colors(&cell("a.jpg"), &types), normal);
    }
}
