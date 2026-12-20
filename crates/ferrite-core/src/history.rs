//! Back / forward history of the folders a pane visited, like a browser's:
//! visiting a new folder after going back drops the forward entries.

use std::path::PathBuf;

/// The most visits kept on each side.
pub const MAX_ENTRIES: usize = 100;

/// A folder and the item that was selected in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Visit {
    pub dir: PathBuf,
    pub selected: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct History {
    back: Vec<Visit>,
    forward: Vec<Visit>,
    here: Option<PathBuf>,
}

impl History {
    /// The folder history considers current.
    pub fn here(&self) -> Option<&PathBuf> {
        self.here.as_ref()
    }

    /// Moved to `dir`. `left_selected` is what was selected in the folder
    /// being left, so going back selects it again.
    pub fn visit(&mut self, dir: PathBuf, left_selected: Option<String>) {
        if self.here.as_ref() == Some(&dir) {
            return;
        }
        if let Some(prev) = self.here.take() {
            push(
                &mut self.back,
                Visit {
                    dir: prev,
                    selected: left_selected,
                },
            );
        }
        self.forward.clear();
        self.here = Some(dir);
    }

    /// Steps back; `selected` is what is selected now (kept for forward).
    pub fn back(&mut self, selected: Option<String>) -> Option<Visit> {
        let target = self.back.pop()?;
        if let Some(here) = self.here.replace(target.dir.clone()) {
            push(
                &mut self.forward,
                Visit {
                    dir: here,
                    selected,
                },
            );
        }
        Some(target)
    }

    /// Steps forward again after [`History::back`].
    pub fn forward(&mut self, selected: Option<String>) -> Option<Visit> {
        let target = self.forward.pop()?;
        if let Some(here) = self.here.replace(target.dir.clone()) {
            push(
                &mut self.back,
                Visit {
                    dir: here,
                    selected,
                },
            );
        }
        Some(target)
    }

    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }
}

fn push(stack: &mut Vec<Visit>, visit: Visit) {
    stack.push(visit);
    if stack.len() > MAX_ENTRIES {
        stack.remove(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn back_and_forward_like_a_browser() {
        let mut h = History::default();
        h.visit(p("/a"), None);
        h.visit(p("/b"), Some("file-in-a".into()));
        h.visit(p("/c"), Some("file-in-b".into()));
        assert!(!h.can_go_forward());

        let v = h.back(Some("file-in-c".into())).unwrap();
        assert_eq!(
            v,
            Visit {
                dir: p("/b"),
                selected: Some("file-in-b".into())
            }
        );
        let v = h.back(None).unwrap();
        assert_eq!(v.dir, p("/a"));
        assert!(!h.can_go_back());
        assert!(h.back(None).is_none());

        let v = h.forward(None).unwrap();
        assert_eq!(v.dir, p("/b"));
        let v = h.forward(None).unwrap();
        assert_eq!(
            v,
            Visit {
                dir: p("/c"),
                selected: Some("file-in-c".into())
            }
        );
        assert!(!h.can_go_forward());
    }

    #[test]
    fn a_new_visit_after_going_back_drops_forward() {
        let mut h = History::default();
        for d in ["/a", "/b", "/c"] {
            h.visit(p(d), None);
        }
        h.back(None);
        h.visit(p("/d"), None);
        assert!(!h.can_go_forward());
        assert_eq!(h.back(None).unwrap().dir, p("/b"));
    }

    #[test]
    fn revisiting_the_same_folder_is_not_a_step_and_size_is_capped() {
        let mut h = History::default();
        h.visit(p("/a"), None);
        h.visit(p("/a"), None);
        assert!(!h.can_go_back());
        for i in 0..(MAX_ENTRIES + 50) {
            h.visit(p(&format!("/{i}")), None);
        }
        let mut steps = 0;
        while h.back(None).is_some() {
            steps += 1;
        }
        assert_eq!(steps, MAX_ENTRIES);
    }
}
