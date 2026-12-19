//! Named workspaces: tabs and their pane layouts, saved to
//! `workspaces.toml` and restored with `Ctrl+1..9`.

use serde::{Deserialize, Serialize};

use crate::layout::Node;

/// One tab: its panes (leaves are folder paths) and the focused pane.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TabLayout {
    pub panes: Node<String>,
    /// Index of the focused pane among `panes.leaves()`.
    #[serde(default)]
    pub focus: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    pub name: String,
    pub tabs: Vec<TabLayout>,
    #[serde(default)]
    pub active_tab: usize,
}

/// Everything in `workspaces.toml`, in slot order (slot 1 is first).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Workspaces {
    #[serde(default, rename = "workspace")]
    pub list: Vec<Workspace>,
}

impl Workspaces {
    pub fn from_toml(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| e.to_string())
    }

    pub fn to_toml(&self) -> String {
        toml::to_string(self).unwrap_or_default()
    }

    /// Saves `workspace`, replacing one with the same name (keeping its
    /// slot) or appending. Returns its 1-based slot.
    pub fn save(&mut self, workspace: Workspace) -> usize {
        let name = workspace.name.trim().to_lowercase();
        match self
            .list
            .iter()
            .position(|w| w.name.trim().to_lowercase() == name)
        {
            Some(i) => {
                self.list[i] = workspace;
                i + 1
            }
            None => {
                self.list.push(workspace);
                self.list.len()
            }
        }
    }

    /// The workspace in 1-based `slot`.
    pub fn slot(&self, slot: usize) -> Option<&Workspace> {
        slot.checked_sub(1).and_then(|i| self.list.get(i))
    }

    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.list.len();
        self.list.retain(|w| w.name != name);
        self.list.len() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Axis;

    fn sample(name: &str) -> Workspace {
        let mut panes = Node::leaf("/a".to_owned());
        panes.split(&"/a".to_owned(), Axis::Vertical, "/b c".to_owned());
        Workspace {
            name: name.to_owned(),
            tabs: vec![
                TabLayout { panes, focus: 1 },
                TabLayout {
                    panes: Node::leaf("/c".to_owned()),
                    focus: 0,
                },
            ],
            active_tab: 1,
        }
    }

    #[test]
    fn round_trips_through_toml() {
        let mut all = Workspaces::default();
        all.save(sample("Work"));
        all.save(sample("Home"));
        let text = all.to_toml();
        assert_eq!(Workspaces::from_toml(&text).unwrap(), all, "{text}");
        assert!(Workspaces::from_toml("").unwrap().list.is_empty());
        assert!(Workspaces::from_toml("workspace = 3").is_err());
    }

    #[test]
    fn saving_a_known_name_keeps_its_slot() {
        let mut all = Workspaces::default();
        assert_eq!(all.save(sample("Work")), 1);
        assert_eq!(all.save(sample("Home")), 2);
        let mut again = sample("work");
        again.active_tab = 0;
        assert_eq!(all.save(again), 1);
        assert_eq!(all.list.len(), 2);
        assert_eq!(all.slot(1).unwrap().active_tab, 0);
        assert!(all.slot(0).is_none() && all.slot(3).is_none());
        assert!(all.remove("Home"));
        assert_eq!(all.list.len(), 1);
    }
}
