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
}
