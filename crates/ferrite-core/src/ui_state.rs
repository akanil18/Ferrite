//! Small view settings remembered between runs (`ui.toml` in the config
//! dir): column widths and similar choices made in the UI, not in the
//! config files. Missing or broken values fall back to the defaults.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::entry::SortOrder;

/// Default width of a Miller column (the design's 310 px).
pub const DEFAULT_COLUMN_WIDTH: f32 = 310.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiState {
    /// Preferred widths of the parent, current and child columns.
    pub columns: [f32; 3],
    /// How folders are sorted.
    pub sort: SortOrder,
    /// List hidden files and folders (dotfiles, the hidden attribute).
    pub show_hidden: bool,
    /// List protected operating system files too (with hidden ones shown).
    pub show_system: bool,
    /// Show file names without their extension.
    pub hide_extensions: bool,
    /// Size, %, items and modified columns in the current folder.
    pub details: bool,
    /// The navigation sidebar (Ctrl+B) is shown.
    pub sidebar: bool,
    /// The command bar for mouse users is shown.
    pub toolbar: bool,
    /// Folders pinned to the sidebar, in the user's order.
    pub pinned: Vec<PathBuf>,
    /// Marks (`m<letter>`), by letter.
    pub marks: BTreeMap<String, PathBuf>,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            columns: [DEFAULT_COLUMN_WIDTH; 3],
            sort: SortOrder::default(),
            show_hidden: false,
            show_system: false,
            hide_extensions: false,
            details: false,
            sidebar: false,
            toolbar: false,
            pinned: Vec::new(),
            marks: BTreeMap::new(),
        }
    }
}

impl UiState {
    /// What listings include, and their order.
    pub fn list_options(&self) -> crate::listing::ListOptions {
        crate::listing::ListOptions {
            sort: self.sort,
            show_hidden: self.show_hidden,
            show_system: self.show_system,
        }
    }
}

impl UiState {
    /// Pins `dir` to the sidebar, or unpins it when it is pinned already.
    /// Returns true when it is pinned now.
    pub fn toggle_pin(&mut self, dir: &std::path::Path) -> bool {
        match self.pinned.iter().position(|p| p == dir) {
            Some(i) => {
                self.pinned.remove(i);
                false
            }
            None => {
                self.pinned.push(dir.to_path_buf());
                true
            }
        }
    }

    pub fn from_toml(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| e.to_string())
    }

    pub fn to_toml(&self) -> String {
        toml::to_string(self).unwrap_or_default()
    }

    /// Removes marks whose target is gone (renamed or deleted while Ferrite
    /// was closed). Touches the disk: call it at startup, not per frame.
    /// Returns the letters removed.
    pub fn drop_missing_marks(&mut self) -> Vec<String> {
        let gone: Vec<String> = self
            .marks
            .iter()
            .filter(|(_, path)| !path.exists())
            .map(|(letter, _)| letter.clone())
            .collect();
        for letter in &gone {
            self.marks.remove(letter);
        }
        gone
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_fills_in_missing_values() {
        let state = UiState {
            columns: [200.0, 450.5, 300.0],
            sort: SortOrder::new(crate::entry::SortKey::Modified),
            show_hidden: true,
            show_system: false,
            hide_extensions: true,
            details: true,
            sidebar: true,
            toolbar: true,
            pinned: vec![PathBuf::from("/home/me/work")],
            marks: [("a".to_owned(), PathBuf::from("/home/me/notes.md"))].into(),
        };
        assert_eq!(UiState::from_toml(&state.to_toml()).unwrap(), state);
        assert_eq!(UiState::from_toml("").unwrap(), UiState::default());
        assert!(UiState::from_toml("columns = \"wide\"").is_err());
    }

    #[test]
    fn pins_toggle_and_keep_their_order() {
        let mut state = UiState::default();
        assert!(state.toggle_pin(std::path::Path::new("/a")));
        assert!(state.toggle_pin(std::path::Path::new("/b")));
        assert!(!state.toggle_pin(std::path::Path::new("/a")));
        assert!(state.toggle_pin(std::path::Path::new("/a")));
        assert_eq!(state.pinned, [PathBuf::from("/b"), PathBuf::from("/a")]);
    }

    #[test]
    fn marks_to_missing_files_are_dropped() {
        let tmp = tempfile::tempdir().unwrap();
        let kept = tmp.path().join("kept.txt");
        std::fs::write(&kept, "").unwrap();
        let mut state = UiState::default();
        state.marks.insert("a".into(), kept.clone());
        state.marks.insert("b".into(), tmp.path().join("gone.txt"));
        assert_eq!(state.drop_missing_marks(), ["b"]);
        assert_eq!(state.marks, [("a".to_owned(), kept)].into());
    }
}
