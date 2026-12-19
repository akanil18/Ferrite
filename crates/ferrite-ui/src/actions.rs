//! Every user-facing action. The keymap binds keys to these, and the command
//! palette lists them, so each action has a stable id (used in `keys.toml`)
//! and a human title.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Action {
    MoveDown,
    MoveUp,
    PageDown,
    PageUp,
    First,
    Last,
    Parent,
    Open,
    CommandPalette,
    HintJump,
    EditPath,
    ToggleVisual,
    SetMark,
    JumpToMark,
    Cancel,
    TogglePreview,
    Undo,
    Redo,
    Copy,
    Cut,
    Paste,
    Trash,
    BulkRename,
    NewFolder,
    Compress,
    Refresh,
    Search,
    FrecencyJump,
    Timeline,
}

impl Action {
    /// Every action, in palette order.
    pub const ALL: &'static [Action] = &[
        Action::CommandPalette,
        Action::Search,
        Action::FrecencyJump,
        Action::Timeline,
        Action::EditPath,
        Action::HintJump,
        Action::ToggleVisual,
        Action::SetMark,
        Action::JumpToMark,
        Action::TogglePreview,
        Action::Copy,
        Action::Cut,
        Action::Paste,
        Action::Trash,
        Action::BulkRename,
        Action::NewFolder,
        Action::Compress,
        Action::Undo,
        Action::Redo,
        Action::Refresh,
        Action::Open,
        Action::Parent,
        Action::MoveDown,
        Action::MoveUp,
        Action::PageDown,
        Action::PageUp,
        Action::First,
        Action::Last,
        Action::Cancel,
    ];

    /// Stable identifier, used as the key in `keys.toml`.
    pub fn id(self) -> &'static str {
        match self {
            Action::MoveDown => "move_down",
            Action::MoveUp => "move_up",
            Action::PageDown => "page_down",
            Action::PageUp => "page_up",
            Action::First => "first",
            Action::Last => "last",
            Action::Parent => "parent",
            Action::Open => "open",
            Action::CommandPalette => "command_palette",
            Action::HintJump => "hint_jump",
            Action::EditPath => "edit_path",
            Action::ToggleVisual => "visual_mode",
            Action::SetMark => "set_mark",
            Action::JumpToMark => "jump_to_mark",
            Action::Cancel => "cancel",
            Action::TogglePreview => "toggle_preview",
            Action::Undo => "undo",
            Action::Redo => "redo",
            Action::Copy => "copy",
            Action::Cut => "cut",
            Action::Paste => "paste",
            Action::Trash => "trash",
            Action::BulkRename => "bulk_rename",
            Action::NewFolder => "new_folder",
            Action::Compress => "compress",
            Action::Refresh => "refresh",
            Action::Search => "search",
            Action::FrecencyJump => "frecency_jump",
            Action::Timeline => "timeline",
        }
    }

    /// Title shown in the command palette.
    pub fn title(self) -> &'static str {
        match self {
            Action::MoveDown => "Move down",
            Action::MoveUp => "Move up",
            Action::PageDown => "Page down",
            Action::PageUp => "Page up",
            Action::First => "Go to first item",
            Action::Last => "Go to last item",
            Action::Parent => "Go to parent folder",
            Action::Open => "Open folder",
            Action::CommandPalette => "Command palette",
            Action::HintJump => "Jump to visible item (hints)",
            Action::EditPath => "Edit path",
            Action::ToggleVisual => "Toggle visual (range) selection",
            Action::SetMark => "Set mark",
            Action::JumpToMark => "Jump to mark",
            Action::Cancel => "Cancel / leave mode",
            Action::TogglePreview => "Toggle preview pane",
            Action::Undo => "Undo",
            Action::Redo => "Redo",
            Action::Copy => "Copy",
            Action::Cut => "Cut",
            Action::Paste => "Paste here",
            Action::Trash => "Move to trash",
            Action::BulkRename => "Rename (bulk)",
            Action::NewFolder => "New folder",
            Action::Compress => "Compress to zip",
            Action::Refresh => "Refresh",
            Action::Search => "Search files",
            Action::FrecencyJump => "Jump to a frequent folder",
            Action::Timeline => "Timeline: recently changed files",
        }
    }

    pub fn from_id(id: &str) -> Option<Action> {
        Action::ALL.iter().copied().find(|a| a.id() == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn ids_and_titles_are_unique_and_round_trip() {
        let mut ids = HashSet::new();
        let mut titles = HashSet::new();
        for &a in Action::ALL {
            assert!(ids.insert(a.id()), "duplicate id {}", a.id());
            assert!(titles.insert(a.title()), "duplicate title {}", a.title());
            assert_eq!(Action::from_id(a.id()), Some(a));
        }
    }
}
