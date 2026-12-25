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
    /// Whole-UI zoom (Ctrl+= / Ctrl+- / Ctrl+0), 1.0 is 100%.
    pub zoom: f32,
    /// Draw the themed file icons instead of the system's.
    pub themed_icons: bool,
    /// Folders pinned to the sidebar, in the user's order.
    pub pinned: Vec<PathBuf>,
    /// Marks (`m<letter>`), by letter.
    pub marks: BTreeMap<String, PathBuf>,
    /// View chosen per folder (subfolders inherit it), by path.
    pub views: BTreeMap<String, FolderView>,
}

/// How one folder is shown: `view` is `columns`, `list` or `grid`, `group`
/// is `none`, `type`, `modified`, `size` or `kind`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FolderView {
    pub view: String,
    pub group: String,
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
            zoom: 1.0,
            themed_icons: false,
            pinned: Vec::new(),
            marks: BTreeMap::new(),
            views: BTreeMap::new(),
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

/// Zoom limits and step for Ctrl+= / Ctrl+-.
pub const ZOOM_MIN: f32 = 0.5;
pub const ZOOM_MAX: f32 = 3.0;
pub const ZOOM_STEP: f32 = 0.1;

impl UiState {
    /// Changes the zoom by `steps` (±1), within the limits, rounded to the
    /// step so repeated presses land on round percentages.
    pub fn zoom_by(&mut self, steps: f32) -> f32 {
        let z = (self.zoom + steps * ZOOM_STEP).clamp(ZOOM_MIN, ZOOM_MAX);
        self.zoom = (z / ZOOM_STEP).round() * ZOOM_STEP;
        self.zoom
    }

    /// The zoom to apply: a broken value from `ui.toml` falls back to 100%.
    pub fn zoom_factor(&self) -> f32 {
        if self.zoom.is_finite() {
            self.zoom.clamp(ZOOM_MIN, ZOOM_MAX)
        } else {
            1.0
        }
    }

    /// The view for `dir`: its own, else the nearest parent's.
    pub fn view_for(&self, dir: &std::path::Path) -> Option<&FolderView> {
        dir.ancestors()
            .find_map(|d| self.views.get(d.to_string_lossy().as_ref()))
    }

    /// Remembers the view for `dir`; the plain columns view is the default
    /// and is stored only where a parent has another view.
    pub fn set_view(&mut self, dir: &std::path::Path, view: FolderView) {
        let key = dir.to_string_lossy().into_owned();
        self.views.remove(&key);
        let inherited = self.view_for(dir).cloned().unwrap_or(FolderView {
            view: "columns".into(),
            group: "none".into(),
        });
        if inherited != view {
            self.views.insert(key, view);
        }
    }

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
            .filter(|(_, path)| !crate::remote::is_remote(path) && !path.exists())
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
            zoom: 1.25,
            themed_icons: true,
            pinned: vec![PathBuf::from("/home/me/work")],
            marks: [("a".to_owned(), PathBuf::from("/home/me/notes.md"))].into(),
            views: [(
                "/home/me/Pictures".to_owned(),
                FolderView {
                    view: "grid".into(),
                    group: "none".into(),
                },
            )]
            .into(),
        };
        assert_eq!(UiState::from_toml(&state.to_toml()).unwrap(), state);
        assert_eq!(UiState::from_toml("").unwrap(), UiState::default());
        assert!(UiState::from_toml("columns = \"wide\"").is_err());
    }

    #[test]
    fn zoom_steps_stay_round_and_within_limits() {
        let mut state = UiState::default();
        assert!((state.zoom_by(1.0) - 1.1).abs() < 1e-6);
        for _ in 0..40 {
            state.zoom_by(1.0);
        }
        assert!((state.zoom - ZOOM_MAX).abs() < 1e-6);
        for _ in 0..40 {
            state.zoom_by(-1.0);
        }
        assert!((state.zoom - ZOOM_MIN).abs() < 1e-6);
        state.zoom = f32::NAN;
        assert_eq!(state.zoom_factor(), 1.0);
    }

    #[test]
    fn folder_views_are_inherited_and_stored_only_when_different() {
        let list = FolderView {
            view: "list".into(),
            group: "type".into(),
        };
        let columns = FolderView {
            view: "columns".into(),
            group: "none".into(),
        };
        let mut state = UiState::default();
        let root = std::path::Path::new("/home/me/Pictures");
        state.set_view(root, list.clone());
        assert_eq!(state.view_for(&root.join("2026/june")), Some(&list));
        // Same as the parent: nothing stored.
        state.set_view(&root.join("2026"), list.clone());
        assert_eq!(state.views.len(), 1);
        // Back to columns under a list parent: stored as an exception.
        state.set_view(&root.join("raw"), columns.clone());
        assert_eq!(state.view_for(&root.join("raw/x")), Some(&columns));
        state.set_view(root, columns);
        assert!(
            state
                .views
                .contains_key(&root.join("raw").to_string_lossy().into_owned())
        );
        assert!(!state.views.contains_key(root.to_str().unwrap()));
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
