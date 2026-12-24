//! The tiling pane tree: leaves are panes, splits divide their area in two.
//!
//! Generic over the leaf so the UI can use pane ids while saved workspaces
//! use folder paths. No GUI types here: rectangles are `[x, y, w, h]`.

use serde::{Deserialize, Serialize};

/// How a split divides its area.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Axis {
    /// A vertical divider: panes side by side.
    Vertical,
    /// A horizontal divider: panes stacked.
    Horizontal,
}

/// `[x, y, width, height]`.
pub type Area = [f32; 4];

/// The draggable gap of one split (see [`Node::dividers`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Divider {
    pub path: Vec<bool>,
    pub axis: Axis,
    pub gap: Area,
    pub span: Area,
}

impl Divider {
    /// The ratio that puts the gap's middle at `pos` (x or y by axis).
    pub fn ratio_at(&self, pos: f32, gap: f32) -> f32 {
        let [x, y, w, h] = self.span;
        let (start, len) = match self.axis {
            Axis::Vertical => (x, w),
            Axis::Horizontal => (y, h),
        };
        let usable = (len - gap).max(1.0);
        ((pos - start - gap / 2.0) / usable).clamp(0.1, 0.9)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Node<T> {
    Leaf {
        pane: T,
    },
    Split {
        axis: Axis,
        /// Share of the area given to `first`, 0.1–0.9.
        ratio: f32,
        first: Box<Node<T>>,
        second: Box<Node<T>>,
    },
}

impl<T: Clone + PartialEq> Node<T> {
    pub fn leaf(pane: T) -> Self {
        Node::Leaf { pane }
    }

    /// Leaves in reading order (left to right, top to bottom).
    pub fn leaves(&self) -> Vec<T> {
        let mut out = Vec::new();
        self.collect(&mut out);
        out
    }

    fn collect(&self, out: &mut Vec<T>) {
        match self {
            Node::Leaf { pane } => out.push(pane.clone()),
            Node::Split { first, second, .. } => {
                first.collect(out);
                second.collect(out);
            }
        }
    }

    pub fn contains(&self, target: &T) -> bool {
        match self {
            Node::Leaf { pane } => pane == target,
            Node::Split { first, second, .. } => first.contains(target) || second.contains(target),
        }
    }

    /// Splits the leaf `target` in two, with `new` after it. Returns false
    /// when `target` is not in the tree.
    pub fn split(&mut self, target: &T, axis: Axis, new: T) -> bool {
        match self {
            Node::Leaf { pane } if pane == target => {
                let old = Node::leaf(pane.clone());
                *self = Node::Split {
                    axis,
                    ratio: 0.5,
                    first: Box::new(old),
                    second: Box::new(Node::leaf(new)),
                };
                true
            }
            Node::Leaf { .. } => false,
            Node::Split { first, second, .. } => {
                first.split(target, axis, new.clone()) || second.split(target, axis, new)
            }
        }
    }

    /// Removes the leaf `target`; its sibling takes the space. The last
    /// pane cannot be removed. Returns whether something was removed.
    pub fn remove(&mut self, target: &T) -> bool {
        let Node::Split { first, second, .. } = self else {
            return false;
        };
        let keep = if matches!(&**first, Node::Leaf { pane } if pane == target) {
            Some((**second).clone())
        } else if matches!(&**second, Node::Leaf { pane } if pane == target) {
            Some((**first).clone())
        } else {
            None
        };
        match keep {
            Some(node) => {
                *self = node;
                true
            }
            None => first.remove(target) || second.remove(target),
        }
    }

    /// Each leaf's area inside `area`, with `gap` between siblings.
    pub fn layout(&self, area: Area, gap: f32) -> Vec<(T, Area)> {
        let mut out = Vec::new();
        self.place(area, gap, &mut out);
        out
    }

    fn place(&self, [x, y, w, h]: Area, gap: f32, out: &mut Vec<(T, Area)>) {
        match self {
            Node::Leaf { pane } => out.push((pane.clone(), [x, y, w, h])),
            Node::Split {
                axis,
                ratio,
                first,
                second,
            } => {
                let ratio = ratio.clamp(0.1, 0.9);
                match axis {
                    Axis::Vertical => {
                        let a = ((w - gap) * ratio).max(0.0);
                        first.place([x, y, a, h], gap, out);
                        second.place([x + a + gap, y, (w - a - gap).max(0.0), h], gap, out);
                    }
                    Axis::Horizontal => {
                        let a = ((h - gap) * ratio).max(0.0);
                        first.place([x, y, w, a], gap, out);
                        second.place([x, y + a + gap, w, (h - a - gap).max(0.0)], gap, out);
                    }
                }
            }
        }
    }

    /// The gap between each split's two sides, for dragging: the split's
    /// path (false = first, true = second at each level), its axis, the
    /// gap's area and the whole split's area.
    pub fn dividers(&self, area: Area, gap: f32) -> Vec<Divider> {
        let mut out = Vec::new();
        self.collect_dividers(area, gap, &mut Vec::new(), &mut out);
        out
    }

    fn collect_dividers(
        &self,
        [x, y, w, h]: Area,
        gap: f32,
        path: &mut Vec<bool>,
        out: &mut Vec<Divider>,
    ) {
        let Node::Split {
            axis,
            ratio,
            first,
            second,
        } = self
        else {
            return;
        };
        let ratio = ratio.clamp(0.1, 0.9);
        let (gap_area, a, b) = match axis {
            Axis::Vertical => {
                let a = ((w - gap) * ratio).max(0.0);
                (
                    [x + a, y, gap, h],
                    [x, y, a, h],
                    [x + a + gap, y, (w - a - gap).max(0.0), h],
                )
            }
            Axis::Horizontal => {
                let a = ((h - gap) * ratio).max(0.0);
                (
                    [x, y + a, w, gap],
                    [x, y, w, a],
                    [x, y + a + gap, w, (h - a - gap).max(0.0)],
                )
            }
        };
        out.push(Divider {
            path: path.clone(),
            axis: *axis,
            gap: gap_area,
            span: [x, y, w, h],
        });
        path.push(false);
        first.collect_dividers(a, gap, path, out);
        path.pop();
        path.push(true);
        second.collect_dividers(b, gap, path, out);
        path.pop();
    }

    /// Sets the ratio of the split at `path` (clamped to 0.1–0.9).
    pub fn set_ratio(&mut self, path: &[bool], value: f32) -> bool {
        match (self, path.split_first()) {
            (Node::Split { ratio, .. }, None) => {
                *ratio = value.clamp(0.1, 0.9);
                true
            }
            (Node::Split { first, second, .. }, Some((&side, rest))) => {
                if side { second } else { first }.set_ratio(rest, value)
            }
            (Node::Leaf { .. }, _) => false,
        }
    }

    /// The same tree with every leaf mapped (pane ids ↔ saved paths).
    pub fn map<U>(&self, f: &mut impl FnMut(&T) -> U) -> Node<U> {
        match self {
            Node::Leaf { pane } => Node::Leaf { pane: f(pane) },
            Node::Split {
                axis,
                ratio,
                first,
                second,
            } => Node::Split {
                axis: *axis,
                ratio: *ratio,
                first: Box::new(first.map(f)),
                second: Box::new(second.map(f)),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_and_layout_side_by_side_then_stacked() {
        let mut root = Node::leaf(1);
        assert!(root.split(&1, Axis::Vertical, 2));
        assert!(root.split(&2, Axis::Horizontal, 3));
        assert!(!root.split(&9, Axis::Vertical, 4));
        assert_eq!(root.leaves(), vec![1, 2, 3]);

        let areas = root.layout([0.0, 0.0, 202.0, 102.0], 2.0);
        assert_eq!(areas[0], (1, [0.0, 0.0, 100.0, 102.0]));
        assert_eq!(areas[1], (2, [102.0, 0.0, 100.0, 50.0]));
        assert_eq!(areas[2], (3, [102.0, 52.0, 100.0, 50.0]));
    }

    #[test]
    fn remove_gives_the_space_to_the_sibling() {
        let mut root = Node::leaf(1);
        root.split(&1, Axis::Vertical, 2);
        root.split(&2, Axis::Horizontal, 3);
        assert!(root.remove(&2));
        assert_eq!(root.leaves(), vec![1, 3]);
        assert!(root.remove(&1));
        assert_eq!(root, Node::leaf(3));
        assert!(!root.remove(&3), "the last pane stays");
    }

    #[test]
    fn maps_leaves_and_keeps_shape() {
        let mut root = Node::leaf(1);
        root.split(&1, Axis::Horizontal, 2);
        let named = root.map(&mut |id| format!("/p{id}"));
        assert_eq!(named.leaves(), vec!["/p1".to_owned(), "/p2".to_owned()]);
        assert!(named.contains(&"/p2".to_owned()));
    }

    #[test]
    fn dividers_hit_and_drag_ratios() {
        let mut root = Node::leaf(1);
        root.split(&1, Axis::Vertical, 2);
        root.split(&2, Axis::Horizontal, 3);
        let ds = root.dividers([0.0, 0.0, 210.0, 110.0], 10.0);
        assert_eq!(ds.len(), 2);
        assert_eq!(ds[0].path, Vec::<bool>::new());
        assert_eq!(ds[0].gap, [100.0, 0.0, 10.0, 110.0]);
        assert_eq!(ds[1].path, [true]);
        assert_eq!(ds[1].axis, Axis::Horizontal);
        assert_eq!(ds[1].gap, [110.0, 50.0, 100.0, 10.0]);

        let r = ds[0].ratio_at(55.0, 10.0);
        assert!((r - 0.25).abs() < 1e-6, "{r}");
        assert_eq!(ds[0].ratio_at(-50.0, 10.0), 0.1);
        assert_eq!(ds[0].ratio_at(500.0, 10.0), 0.9);
        assert!(root.set_ratio(&ds[0].path, r));
        assert!(root.set_ratio(&[true], 0.95));
        let placed = root.layout([0.0, 0.0, 210.0, 110.0], 10.0);
        assert_eq!(placed[0], (1, [0.0, 0.0, 50.0, 110.0]));
        assert_eq!(placed[1].1[3], 90.0, "clamped to 0.9");
        assert!(!root.set_ratio(&[false, true], 0.5), "no split there");
    }
}
