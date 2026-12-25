//! Keyboard bindings: one table from key chords to [`Action`]s. Chords are
//! written as strings like `"ctrl+shift+z"`, so `keys.toml` can override any
//! binding.

use std::collections::BTreeMap;

use egui::{InputState, Key, Modifiers};

pub use crate::actions::Action;

/// A key plus modifiers, e.g. Ctrl+K.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Chord {
    pub key: Key,
    pub modifiers: Modifiers,
}

impl Chord {
    pub const fn plain(key: Key) -> Self {
        Self {
            key,
            modifiers: Modifiers::NONE,
        }
    }

    /// Parses `"j"`, `"ctrl+k"`, `"ctrl+shift+z"`, `"space"`, `"'"`, `"\\"`.
    /// `ctrl` means Cmd on macOS.
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let mut modifiers = Modifiers::NONE;
        let mut key = None;
        // Split on '+', but a trailing "+" is the plus key itself.
        let parts: Vec<&str> = if text.len() > 1 && text.ends_with("++") {
            let mut p: Vec<&str> = text[..text.len() - 2].split('+').collect();
            p.push("+");
            p
        } else if text == "+" {
            vec!["+"]
        } else {
            text.split('+').collect()
        };
        for (i, part) in parts.iter().enumerate() {
            let last = i + 1 == parts.len();
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" | "cmd" | "command" if !last => {
                    modifiers |= Modifiers::COMMAND;
                }
                "shift" if !last => modifiers |= Modifiers::SHIFT,
                "alt" | "option" if !last => modifiers |= Modifiers::ALT,
                _ if last => key = Some(parse_key(part)?),
                other => return Err(format!("unknown modifier `{other}` in `{text}`")),
            }
        }
        key.map(|key| Self { key, modifiers })
            .ok_or_else(|| format!("no key in `{text}`"))
    }

    /// Display form: `Ctrl+Shift+Z`, `J`, `Space`.
    pub fn label(&self) -> String {
        let mut out = String::new();
        if self.modifiers.command || self.modifiers.ctrl || self.modifiers.mac_cmd {
            out.push_str("Ctrl+");
        }
        if self.modifiers.alt {
            out.push_str("Alt+");
        }
        if self.modifiers.shift {
            out.push_str("Shift+");
        }
        out.push_str(match self.key {
            Key::ArrowDown => "Down",
            Key::ArrowUp => "Up",
            Key::ArrowLeft => "Left",
            Key::ArrowRight => "Right",
            Key::Space => "Space",
            Key::Escape => "Esc",
            Key::Quote => "'",
            Key::Backslash => "\\",
            Key::Slash => "/",
            key => key.symbol_or_name(),
        });
        out
    }

    /// The form `keys.toml` uses: `ctrl+shift+z`.
    pub fn to_config(&self) -> String {
        self.label().to_ascii_lowercase()
    }

    fn modifier_count(&self) -> u8 {
        let m = self.modifiers;
        u8::from(m.command || m.ctrl) + u8::from(m.shift) + u8::from(m.alt)
    }
}

fn parse_key(name: &str) -> Result<Key, String> {
    let lower = name.to_ascii_lowercase();
    let canonical = match lower.as_str() {
        "esc" => "Escape",
        "space" => "Space",
        "enter" | "return" => "Enter",
        "backspace" => "Backspace",
        "tab" => "Tab",
        "delete" | "del" => "Delete",
        "home" => "Home",
        "end" => "End",
        "pageup" => "PageUp",
        "pagedown" => "PageDown",
        "up" => "Up",
        "down" => "Down",
        "left" => "Left",
        "right" => "Right",
        _ => name,
    };
    Key::from_name(canonical)
        .or_else(|| Key::from_name(&canonical.to_ascii_uppercase()))
        .ok_or_else(|| format!("unknown key `{name}`"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Binding {
    pub chord: Chord,
    pub action: Action,
}

#[derive(Clone, Debug)]
pub struct Keymap {
    /// Most-modified chords first, so Ctrl+Shift+Z wins over Ctrl+Z.
    bindings: Vec<Binding>,
    /// `plugin.<id> = [...]` chords, most modifiers first.
    plugins: Vec<(Chord, String)>,
    pub preset: Preset,
}

/// The base set of keys that `keys.toml` changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Preset {
    /// Letters move and act (`j`/`k`, `f`, `z`, ...).
    #[default]
    Vim,
    /// File Explorer's keys; typing letters jumps to a matching name.
    Windows,
}

impl Preset {
    pub fn id(self) -> &'static str {
        match self {
            Preset::Vim => "vim",
            Preset::Windows => "windows",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id.trim().to_ascii_lowercase().as_str() {
            "vim" => Some(Preset::Vim),
            "windows" => Some(Preset::Windows),
            _ => None,
        }
    }
}

/// What the Windows preset changes from [`DEFAULT_BINDINGS`]: Explorer's
/// keys, and no bare letters, which type-ahead uses instead.
pub const WINDOWS_BINDINGS: &[(Action, &[&str])] = &[
    (Action::MoveDown, &["down"]),
    (Action::MoveUp, &["up"]),
    (Action::Parent, &["backspace", "alt+up", "left"]),
    (Action::Open, &["enter", "right"]),
    (Action::Last, &["end"]),
    (Action::HintJump, &[]),
    (Action::ToggleVisual, &[]),
    (Action::SetMark, &[]),
    (Action::JumpToMark, &[]),
    (Action::TogglePreview, &["alt+p"]),
    (Action::Undo, &["ctrl+z"]),
    (Action::Redo, &["ctrl+y", "ctrl+shift+z"]),
    (Action::PauseOps, &[]),
    (Action::CancelOps, &[]),
    (Action::Copy, &["ctrl+c"]),
    (Action::Cut, &["ctrl+x"]),
    (Action::Paste, &["ctrl+v"]),
    (Action::Trash, &["delete"]),
    (Action::Search, &["ctrl+f", "ctrl+e", "f3"]),
    (Action::Filter, &[]),
    (Action::FrecencyJump, &["ctrl+p"]),
    (Action::EditPath, &["ctrl+l", "alt+d", "f4"]),
    (Action::NewTab, &["ctrl+t"]),
    (Action::NewWindow, &["ctrl+n"]),
    (Action::ToggleTerminal, &["ctrl+shift+t"]),
    (Action::CloseTab, &["ctrl+w"]),
    (Action::ClosePane, &["ctrl+shift+w"]),
    (Action::Timeline, &[]),
    (Action::DiskMap, &[]),
    (Action::LargestFiles, &[]),
    (Action::FindDuplicates, &[]),
    (Action::KeepThisCopy, &[]),
    (Action::Drives, &[]),
    (Action::AnalyzeDrive, &[]),
    (Action::RecycleBin, &[]),
    (Action::ExtractHere, &[]),
    (Action::CleanUp, &[]),
    (Action::TrashGroup, &[]),
    (Action::ToggleSizeBars, &[]),
    (Action::Tag, &[]),
    (Action::SortMenu, &[]),
    (Action::ViewGrid, &["ctrl+shift+3"]),
];

/// Default bindings, as `(action, chords)`. CLAUDE.md section 5.
pub const DEFAULT_BINDINGS: &[(Action, &[&str])] = &[
    (Action::MoveDown, &["j", "down"]),
    (Action::MoveUp, &["k", "up"]),
    (Action::Parent, &["h", "left", "backspace"]),
    (Action::Open, &["l", "right", "enter"]),
    (Action::PageDown, &["pagedown"]),
    (Action::PageUp, &["pageup"]),
    (Action::First, &["home"]),
    (Action::Last, &["end", "shift+g"]),
    (Action::CommandPalette, &["ctrl+k"]),
    (Action::HintJump, &["f"]),
    (Action::EditPath, &["ctrl+l"]),
    (Action::ToggleVisual, &["v"]),
    (Action::SetMark, &["m"]),
    (Action::JumpToMark, &["'"]),
    (Action::Cancel, &["esc"]),
    (Action::TogglePreview, &["space"]),
    (Action::Undo, &["ctrl+z", "u"]),
    (Action::Redo, &["ctrl+shift+z", "ctrl+y"]),
    (Action::PauseOps, &[]),
    (Action::CancelOps, &[]),
    (Action::Copy, &["ctrl+c", "y"]),
    (Action::Cut, &["ctrl+x", "x"]),
    (Action::Paste, &["ctrl+v", "p"]),
    (Action::Trash, &["delete", "shift+d"]),
    (Action::BulkRename, &["ctrl+r"]),
    (Action::NewFolder, &["ctrl+shift+n"]),
    (Action::Refresh, &["f5"]),
    (Action::Search, &["/"]),
    (Action::FrecencyJump, &["z", "ctrl+p"]),
    (Action::Timeline, &["shift+t"]),
    (Action::ToggleTerminal, &["ctrl+t"]),
    (Action::DiskMap, &["shift+m"]),
    (Action::FrameStats, &["f12"]),
    (Action::ToggleSystemIcons, &[]),
    (Action::ViewGrid, &["g", "ctrl+shift+3"]),
    (Action::MoveLeft, &[]),
    (Action::MoveRight, &[]),
    (Action::RestoreFileExplorer, &[]),
    (Action::MakeDefaultFileManager, &[]),
    (Action::GroupByKind, &[]),
    (Action::GroupBySize, &[]),
    (Action::GroupByModified, &[]),
    (Action::GroupByType, &[]),
    (Action::GroupByNone, &[]),
    (Action::GroupNext, &["ctrl+shift+g"]),
    (Action::ViewList, &["ctrl+shift+2"]),
    (Action::ViewColumns, &["ctrl+shift+1"]),
    (Action::SendTo, &[]),
    (Action::Share, &[]),
    (Action::MountImage, &[]),
    (Action::ZoomReset, &["ctrl+0"]),
    (Action::ZoomOut, &["ctrl+-"]),
    (Action::ZoomIn, &["ctrl+=", "ctrl++"]),
    (Action::FreeUpSpace, &[]),
    (Action::ConnectServer, &[]),
    (Action::KeepOnDevice, &[]),
    (Action::ToggleToolbar, &[]),
    (Action::Eject, &[]),
    (Action::PinFolder, &["ctrl+shift+b"]),
    (Action::ToggleSidebar, &["ctrl+b"]),
    (Action::ContextMenu, &["shift+f10"]),
    (Action::ToggleDetails, &["ctrl+d"]),
    (Action::DiskChanges, &[]),
    (Action::TrashGroup, &["shift+x"]),
    (Action::CleanUp, &["shift+c"]),
    (Action::ExtractTo, &[]),
    (Action::ExtractHere, &["shift+e"]),
    (Action::EmptyRecycleBin, &[]),
    (Action::RecycleBin, &["shift+b"]),
    (Action::Drives, &["shift+v"]),
    (Action::AnalyzeDrive, &[]),
    (Action::KeepNewestCopies, &[]),
    (Action::KeepOldestCopies, &[]),
    (Action::KeepThisCopy, &["shift+k"]),
    (Action::FindDuplicates, &["shift+u"]),
    (Action::CopyDifferences, &[]),
    (Action::ComparePanes, &[]),
    (Action::KeyPreset, &[]),
    (Action::Properties, &["alt+enter"]),
    (Action::PreviousVersions, &[]),
    (Action::ExportCsv, &[]),
    (Action::LargestFiles, &["shift+l"]),
    (Action::NewShortcut, &[]),
    (Action::NewItem, &[]),
    (Action::NewFile, &["ctrl+alt+n"]),
    (Action::Tag, &["t"]),
    (Action::Checksum, &[]),
    (Action::CopyName, &[]),
    (Action::CopyPath, &["ctrl+shift+c"]),
    (Action::InvertSelection, &[]),
    (Action::SelectNone, &[]),
    (Action::SelectAll, &["ctrl+a"]),
    (Action::Rename, &["f2"]),
    (Action::Filter, &["ctrl+f"]),
    (Action::ShowInSystem, &[]),
    (Action::RunAsAdmin, &["ctrl+shift+enter"]),
    (Action::OpenWith, &[]),
    (Action::ToggleExtensions, &[]),
    (Action::ToggleSystemFiles, &[]),
    (Action::ToggleHidden, &["ctrl+h"]),
    (Action::Forward, &["alt+right"]),
    (Action::Back, &["alt+left"]),
    (Action::ReverseSort, &[]),
    (Action::SortByType, &[]),
    (Action::SortByModified, &[]),
    (Action::SortBySize, &[]),
    (Action::SortByName, &[]),
    (Action::SortMenu, &["o"]),
    (Action::ResetColumns, &[]),
    (Action::NarrowerPreview, &["ctrl+alt+right"]),
    (Action::WiderPreview, &["ctrl+alt+left"]),
    (Action::ToggleSizeBars, &["shift+s"]),
    (Action::NewTab, &["ctrl+n"]),
    (Action::NewWindow, &["ctrl+alt+w"]),
    (Action::Settings, &["ctrl+,"]),
    (Action::CloseTab, &["ctrl+shift+w"]),
    (Action::NextTab, &["ctrl+tab"]),
    (Action::PrevTab, &["ctrl+shift+tab"]),
    (Action::SplitVertical, &["ctrl+\\"]),
    (Action::SplitHorizontal, &["ctrl+shift+\\"]),
    (Action::ClosePane, &["ctrl+w"]),
    (Action::NextPane, &["ctrl+]"]),
    (Action::PrevPane, &["ctrl+["]),
    (Action::CopyToPane, &["f7"]),
    (Action::MoveToPane, &["f8"]),
    (Action::SaveWorkspace, &["ctrl+shift+s"]),
    (Action::Workspace(1), &["ctrl+1"]),
    (Action::Workspace(2), &["ctrl+2"]),
    (Action::Workspace(3), &["ctrl+3"]),
    (Action::Workspace(4), &["ctrl+4"]),
    (Action::Workspace(5), &["ctrl+5"]),
    (Action::Workspace(6), &["ctrl+6"]),
    (Action::Workspace(7), &["ctrl+7"]),
    (Action::Workspace(8), &["ctrl+8"]),
    (Action::Workspace(9), &["ctrl+9"]),
];

impl Default for Keymap {
    fn default() -> Self {
        Self::preset(Preset::Vim)
    }
}

/// `action -> chords` for a preset.
fn base_table(preset: Preset) -> BTreeMap<Action, Vec<String>> {
    let list = |chords: &[&str]| chords.iter().map(|c| c.to_string()).collect();
    let mut table: BTreeMap<Action, Vec<String>> = DEFAULT_BINDINGS
        .iter()
        .map(|(a, c)| (*a, list(c)))
        .collect();
    if preset == Preset::Windows {
        table.extend(WINDOWS_BINDINGS.iter().map(|(a, c)| (*a, list(c))));
    }
    table
}

/// `text` (a `keys.toml`) with its top-level `preset` set to `preset`.
pub fn set_preset(text: &str, preset: Preset) -> String {
    let line = format!("preset = \"{}\"", preset.id());
    let mut out = Vec::new();
    let mut done = false;
    let mut in_table = false;
    for l in text.lines() {
        let t = l.trim_start();
        if t.starts_with('[') {
            if !done {
                out.push(line.clone());
                out.push(String::new());
                done = true;
            }
            in_table = true;
        }
        if !in_table && !done && t.starts_with("preset") && t[6..].trim_start().starts_with('=') {
            out.push(line.clone());
            done = true;
            continue;
        }
        out.push(l.to_owned());
    }
    if !done {
        out.push(line);
    }
    out.join("\n") + "\n"
}

impl Keymap {
    /// Builds a keymap from `action -> chords`. Returns it with any errors
    /// (bad chord strings are skipped, the rest still work).
    pub fn from_table(table: &BTreeMap<Action, Vec<String>>) -> (Self, Vec<String>) {
        let mut errors = Vec::new();
        let mut bindings = Vec::new();
        for (&action, chords) in table {
            for text in chords {
                match Chord::parse(text) {
                    Ok(chord) => bindings.push(Binding { chord, action }),
                    Err(e) => errors.push(format!("{}: {e}", action.id())),
                }
            }
        }
        bindings.sort_by_key(|b| std::cmp::Reverse(b.chord.modifier_count()));
        (
            Self {
                bindings,
                plugins: Vec::new(),
                preset: Preset::Vim,
            },
            errors,
        )
    }

    /// The bindings of `preset` alone.
    pub fn preset(preset: Preset) -> Self {
        let mut map = Self::from_table(&base_table(preset)).0;
        map.preset = preset;
        map
    }

    /// Letters typed with no binding jump to a matching name.
    pub fn type_ahead(&self) -> bool {
        self.preset == Preset::Windows
    }

    /// Default bindings with `overrides` (`action id -> chords`) replacing
    /// the chords of the actions they name.
    pub fn with_overrides(overrides: &BTreeMap<String, Vec<String>>) -> (Self, Vec<String>) {
        Self::preset_with_overrides(Preset::Vim, overrides)
    }

    fn preset_with_overrides(
        preset: Preset,
        overrides: &BTreeMap<String, Vec<String>>,
    ) -> (Self, Vec<String>) {
        let mut table = base_table(preset);
        let mut errors = Vec::new();
        for (id, chords) in overrides {
            match Action::from_id(id) {
                Some(action) => {
                    table.insert(action, chords.clone());
                }
                None => errors.push(format!("unknown action `{id}`")),
            }
        }
        let (mut map, mut more) = Self::from_table(&table);
        map.preset = preset;
        errors.append(&mut more);
        (map, errors)
    }

    /// Reads `keys.toml`: a `[keys]` table of action id to a chord or a
    /// list of chords. Listed actions replace their defaults; an empty list
    /// unbinds. Problems come back alongside a keymap that still works.
    pub fn from_toml(text: &str) -> (Self, Vec<String>) {
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum Chords {
            One(String),
            Many(Vec<String>),
        }
        impl Chords {
            fn list(self) -> Vec<String> {
                match self {
                    Chords::One(c) => vec![c],
                    Chords::Many(c) => c,
                }
            }
        }
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum Entry {
            Chords(Chords),
            Plugins(BTreeMap<String, Chords>),
        }
        #[derive(serde::Deserialize)]
        struct KeysFile {
            #[serde(default)]
            preset: Option<String>,
            #[serde(default)]
            keys: BTreeMap<String, Entry>,
        }
        match toml::from_str::<KeysFile>(text) {
            Ok(file) => {
                let mut overrides = BTreeMap::new();
                let mut plugins = BTreeMap::new();
                let mut errors = Vec::new();
                let preset = match file.preset.as_deref() {
                    None => Preset::Vim,
                    Some(id) => Preset::from_id(id).unwrap_or_else(|| {
                        errors.push(format!("unknown preset `{id}` (vim or windows)"));
                        Preset::Vim
                    }),
                };
                for (id, entry) in file.keys {
                    match entry {
                        Entry::Chords(chords) => {
                            overrides.insert(id, chords.list());
                        }
                        Entry::Plugins(table) if id == "plugin" => {
                            plugins = table.into_iter().map(|(k, c)| (k, c.list())).collect();
                        }
                        Entry::Plugins(_) => errors.push(format!("unknown action `{id}`")),
                    }
                }
                let (mut map, mut more) = Self::preset_with_overrides(preset, &overrides);
                errors.append(&mut more);
                for (id, chords) in plugins {
                    for text in chords {
                        match Chord::parse(&text) {
                            Ok(chord) => map.plugins.push((chord, id.clone())),
                            Err(e) => errors.push(format!("plugin.{id}: {e}")),
                        }
                    }
                }
                map.plugins
                    .sort_by_key(|(c, _)| std::cmp::Reverse(c.modifier_count()));
                (map, errors)
            }
            Err(err) => (Self::default(), vec![err.to_string()]),
        }
    }

    /// The default `keys.toml`, written on first run: every action with its
    /// default chords.
    pub fn default_toml() -> String {
        let mut out = String::from(
            "# Ferrite key bindings: action = [chords]. Saved changes apply at once.\n\
             # Chords look like \"j\", \"ctrl+k\", \"ctrl+shift+z\", \"space\", \"f2\".\n\
             # An empty list unbinds an action; a missing one keeps its default.\n\
             # Plugin commands take chords too: plugin.count_lines = [\"ctrl+alt+c\"]\n\n\
             # Base keys: \"vim\" (letters move and act) or \"windows\" (File Explorer's\n\
             # keys; typing a name jumps to it). The list below shows the vim keys.\n\
             preset = \"vim\"\n\n[keys]\n",
        );
        for (action, chords) in DEFAULT_BINDINGS {
            let list: Vec<String> = chords.iter().map(|c| format!("{c:?}")).collect();
            out.push_str(&format!("{} = [{}]\n", action.id(), list.join(", ")));
        }
        out
    }

    /// Plugin command ids that have chords.
    pub fn plugin_ids(&self) -> impl Iterator<Item = &str> {
        let mut seen = std::collections::BTreeSet::new();
        self.plugins
            .iter()
            .map(|(_, id)| id.as_str())
            .filter(move |id| seen.insert(*id))
    }

    /// The simplest chord bound to plugin command `id`.
    pub fn plugin_shortcut(&self, id: &str) -> Option<Chord> {
        self.plugins
            .iter()
            .filter(|(_, p)| p == id)
            .map(|(c, _)| *c)
            .min_by_key(Chord::modifier_count)
    }

    /// Consumes pressed plugin chords; returns the command ids to run.
    pub fn take_plugin_commands(&self, input: &mut InputState) -> Vec<String> {
        let mut ids = Vec::new();
        for (chord, id) in &self.plugins {
            let presses = input.count_and_consume_key(chord.modifiers, chord.key);
            ids.extend(std::iter::repeat_n(id.clone(), presses));
        }
        ids
    }

    pub fn bindings(&self) -> &[Binding] {
        &self.bindings
    }

    /// The simplest chord bound to `action`, for display (palette, hints).
    pub fn shortcut(&self, action: Action) -> Option<Chord> {
        self.bindings
            .iter()
            .filter(|b| b.action == action)
            .min_by_key(|b| b.chord.modifier_count())
            .map(|b| b.chord)
    }

    /// Consumes this frame's matching key presses (key repeat included) and
    /// returns the actions, one per press.
    pub fn take_actions(&self, input: &mut InputState) -> Vec<Action> {
        let mut actions = Vec::new();
        // The windowing layer turns Ctrl+C/X/V into clipboard events with no
        // key press, so map those back to their chords.
        input.events.retain(|e| {
            let key = match e {
                egui::Event::Copy => Key::C,
                egui::Event::Cut => Key::X,
                egui::Event::Paste(_) => Key::V,
                _ => return true,
            };
            let chord = Chord {
                key,
                modifiers: Modifiers::COMMAND,
            };
            match self.bindings.iter().find(|b| b.chord == chord) {
                Some(b) => {
                    actions.push(b.action);
                    false
                }
                None => true,
            }
        });
        for b in &self.bindings {
            let presses = input.count_and_consume_key(b.chord.modifiers, b.chord.key);
            actions.extend(std::iter::repeat_n(b.action, presses));
        }
        actions
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn chords_round_trip_through_their_config_form() {
        for preset in [Preset::Vim, Preset::Windows] {
            for b in Keymap::preset(preset).bindings() {
                assert_eq!(
                    Chord::parse(&b.chord.to_config()),
                    Ok(b.chord),
                    "{:?}",
                    b.chord
                );
            }
        }
    }

    #[test]
    fn windows_preset_frees_letters_for_type_ahead() {
        let map = Keymap::preset(Preset::Windows);
        assert!(map.type_ahead());
        for b in map.bindings() {
            let bare = b.chord.modifiers.is_none() || b.chord.modifiers == Modifiers::SHIFT;
            let name = b.chord.key.name();
            let printable = name.chars().count() == 1 || b.chord.key == Key::Space;
            assert!(!(bare && printable), "{:?} takes {name}", b.action);
        }
        let key = |a| map.shortcut(a).map(|c| c.label());
        assert_eq!(key(Action::Search).as_deref(), Some("F3"));
        assert!(
            map.bindings()
                .iter()
                .any(|b| b.action == Action::Search && b.chord == Chord::parse("ctrl+f").unwrap())
        );
        assert_eq!(key(Action::CloseTab).as_deref(), Some("Ctrl+W"));
        assert!(
            map.bindings()
                .iter()
                .any(|b| b.action == Action::EditPath && b.chord == Chord::parse("alt+d").unwrap())
        );
        assert!(!Keymap::default().type_ahead());
    }

    #[test]
    fn keys_toml_picks_a_preset_and_overrides_it() {
        let (map, errors) = Keymap::from_toml("preset = \"windows\"\n[keys]\nsearch = [\"f3\"]\n");
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(map.preset, Preset::Windows);
        assert_eq!(
            map.shortcut(Action::Search).map(|c| c.label()).as_deref(),
            Some("F3")
        );
        assert_eq!(
            map.shortcut(Action::MoveDown).map(|c| c.label()).as_deref(),
            Some("Down")
        );
        let (map, errors) = Keymap::from_toml("preset = \"emacs\"\n");
        assert_eq!(map.preset, Preset::Vim);
        assert_eq!(errors.len(), 1);
        let (map, errors) = Keymap::from_toml(&Keymap::default_toml());
        assert!(errors.is_empty() && map.preset == Preset::Vim);
    }

    #[test]
    fn set_preset_rewrites_or_adds_the_line() {
        let text = Keymap::default_toml();
        let windows = set_preset(&text, Preset::Windows);
        assert_eq!(Keymap::from_toml(&windows).0.preset, Preset::Windows);
        assert_eq!(
            windows
                .lines()
                .filter(|l| l.starts_with("preset ="))
                .count(),
            1
        );
        let added = set_preset("# mine\n[keys]\nundo = \"u\"\n", Preset::Windows);
        assert!(
            added.starts_with("# mine\npreset = \"windows\"\n\n[keys]"),
            "{added}"
        );
        let (map, _) = Keymap::from_toml(&added);
        assert_eq!(
            map.shortcut(Action::Undo).map(|c| c.label()).as_deref(),
            Some("U")
        );
        assert_eq!(set_preset("", Preset::Vim), "preset = \"vim\"\n");
    }

    use super::*;
    use std::collections::HashSet;

    #[test]
    fn keys_toml_overrides_and_reports_problems() {
        let (map, errors) = Keymap::from_toml(
            "[keys]\nsearch = \"ctrl+f\"\nhint_jump = []\nnope = [\"x\"]\nundo = [\"ctrl+zz\"]\n",
        );
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert_eq!(
            map.shortcut(Action::Search).unwrap().label(),
            Chord::parse("ctrl+f").unwrap().label()
        );
        assert!(map.shortcut(Action::HintJump).is_none());
        assert!(
            map.shortcut(Action::Redo).is_some(),
            "unlisted actions keep defaults"
        );
        let (_, errors) = Keymap::from_toml("keys = 3");
        assert_eq!(errors.len(), 1);
    }

    #[test]
    fn plugin_commands_take_chords() {
        let (map, errors) = Keymap::from_toml(
            "[keys]\nplugin.count_lines = [\"ctrl+alt+c\", \"g\"]\nplugin.home = \"ctrl+alt+h\"\n\
             plugin.bad = [\"hyper+x\"]\nsearch = \"ctrl+f\"\nnope = { a = \"x\" }\n",
        );
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(errors.iter().any(|e| e.starts_with("plugin.bad")));
        assert_eq!(map.plugin_shortcut("count_lines").unwrap().label(), "G");
        assert_eq!(map.plugin_shortcut("home").unwrap().label(), "Ctrl+Alt+H");
        assert!(map.plugin_shortcut("nope").is_none());
        assert_eq!(
            map.plugin_ids().collect::<Vec<_>>(),
            ["count_lines", "home"]
        );
        assert!(map.shortcut(Action::Search).is_some());

        let mut input = egui::InputState::default();
        input.events = vec![egui::Event::Key {
            key: Key::C,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND | Modifiers::ALT,
        }];
        assert_eq!(map.take_plugin_commands(&mut input), ["count_lines"]);
        assert!(input.events.is_empty());
    }

    #[test]
    fn default_keys_toml_round_trips() {
        let (map, errors) = Keymap::from_toml(&Keymap::default_toml());
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(map.bindings().len(), Keymap::default().bindings().len());
    }

    #[test]
    fn parses_chords() {
        assert_eq!(Chord::parse("j").unwrap(), Chord::plain(Key::J));
        assert_eq!(Chord::parse("Space").unwrap(), Chord::plain(Key::Space));
        assert_eq!(Chord::parse("'").unwrap(), Chord::plain(Key::Quote));
        assert_eq!(Chord::parse("\\").unwrap(), Chord::plain(Key::Backslash));
        let c = Chord::parse("ctrl+shift+z").unwrap();
        assert_eq!(c.key, Key::Z);
        assert!(c.modifiers.command && c.modifiers.shift);
        let plus = Chord::parse("ctrl++").unwrap();
        assert_eq!(plus.key, Key::Plus);
        assert!(Chord::parse("hyper+x").is_err());
        assert!(Chord::parse("ctrl+").is_err());
        assert!(Chord::parse("nosuchkey").is_err());
    }

    #[test]
    fn labels_are_readable() {
        assert_eq!(Chord::parse("ctrl+k").unwrap().label(), "Ctrl+K");
        assert_eq!(
            Chord::parse("ctrl+shift+z").unwrap().label(),
            "Ctrl+Shift+Z"
        );
        assert_eq!(Chord::parse("space").unwrap().label(), "Space");
        assert_eq!(Chord::parse("down").unwrap().label(), "Down");
    }

    #[test]
    fn spec_keys_are_bound() {
        let map = Keymap::default();
        let bound = |s: &str| {
            let chord = Chord::parse(s).unwrap();
            map.bindings()
                .iter()
                .find(|b| b.chord == chord)
                .map(|b| b.action)
        };
        assert_eq!(bound("j"), Some(Action::MoveDown));
        assert_eq!(bound("k"), Some(Action::MoveUp));
        assert_eq!(bound("h"), Some(Action::Parent));
        assert_eq!(bound("l"), Some(Action::Open));
        assert_eq!(bound("f"), Some(Action::HintJump));
        assert_eq!(bound("ctrl+k"), Some(Action::CommandPalette));
        assert_eq!(bound("ctrl+l"), Some(Action::EditPath));
        assert_eq!(bound("v"), Some(Action::ToggleVisual));
        assert_eq!(bound("m"), Some(Action::SetMark));
        assert_eq!(bound("'"), Some(Action::JumpToMark));
        assert_eq!(bound("space"), Some(Action::TogglePreview));
    }

    #[test]
    fn no_chord_is_bound_twice() {
        let map = Keymap::default();
        let mut seen = HashSet::new();
        for b in map.bindings() {
            assert!(seen.insert(b.chord), "{} bound twice", b.chord.label());
        }
    }

    #[test]
    fn modified_chords_are_checked_first() {
        let map = Keymap::default();
        let counts: Vec<u8> = map
            .bindings()
            .iter()
            .map(|b| b.chord.modifier_count())
            .collect();
        assert!(counts.windows(2).all(|w| w[0] >= w[1]));
    }

    #[test]
    fn overrides_replace_defaults_and_report_errors() {
        let mut o = BTreeMap::new();
        o.insert("move_down".to_owned(), vec!["n".to_owned()]);
        o.insert("bogus".to_owned(), vec!["x".to_owned()]);
        o.insert("move_up".to_owned(), vec!["ctrl+nope".to_owned()]);
        let (map, errors) = Keymap::with_overrides(&o);
        assert_eq!(map.shortcut(Action::MoveDown), Some(Chord::plain(Key::N)));
        assert!(
            !map.bindings()
                .iter()
                .any(|b| b.chord == Chord::plain(Key::J))
        );
        assert_eq!(map.shortcut(Action::MoveUp), None);
        assert_eq!(errors.len(), 2, "{errors:?}");
    }

    #[test]
    fn shortcut_prefers_a_plain_key_or_the_first_binding() {
        let map = Keymap::default();
        assert_eq!(
            map.shortcut(Action::CommandPalette).unwrap().label(),
            "Ctrl+K"
        );
        assert!(map.shortcut(Action::MoveDown).is_some());
    }

    #[test]
    fn clipboard_events_map_to_their_chords() {
        let map = Keymap::default();
        let mut input = InputState::default();
        input.events = vec![egui::Event::Copy, egui::Event::Paste("x".into())];
        assert_eq!(map.take_actions(&mut input), [Action::Copy, Action::Paste]);
        assert!(input.events.is_empty());
    }

    #[test]
    fn every_default_binding_parses() {
        for (action, chords) in DEFAULT_BINDINGS {
            for c in *chords {
                assert!(Chord::parse(c).is_ok(), "{}: {c}", action.id());
            }
        }
        assert_eq!(Chord::parse("f2").unwrap(), Chord::plain(Key::F2));
    }
}
