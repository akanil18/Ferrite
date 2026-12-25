//! Wires the Settings view to the app: lists its rows from the live state
//! and turns each change into an edit of a TOML file (comments kept),
//! applied at once and saved on a worker.

use std::collections::HashMap;

use ferrite_core::config_edit::{self, Value};
use ferrite_core::settings::{PreviewSettings, Settings};

use super::{Action, Command, FerriteApp, Keymap, Preset};
use crate::settings_view::{Change, Control, Item, Outcome, Section, SettingsView};
use crate::theme;

fn choice(options: &[(&str, &str)], current: &str) -> Control {
    Control::Choice(
        options
            .iter()
            .map(|(v, l)| ((*v).to_owned(), (*l).to_owned()))
            .collect(),
        current.to_owned(),
    )
}

fn item(section: Section, id: &'static str, label: &str, hint: &str, control: Control) -> Item {
    Item {
        section,
        id,
        label: label.to_owned(),
        hint: hint.to_owned(),
        control,
    }
}

/// What `name` holds on first run.
fn default_text(name: &str) -> String {
    match name {
        "theme.toml" => theme::Palette::default_toml(),
        "keys.toml" => Keymap::default_toml(),
        _ => Settings::default_toml().to_owned(),
    }
}

fn preview_items(settings: &PreviewSettings) -> [Item; 3] {
    [
        item(
            Section::Previews,
            "text_kb",
            "Text read (KB)",
            "How much of a text or code file a preview reads",
            Control::Text(settings.text_kb.to_string()),
        ),
        item(
            Section::Previews,
            "image_megapixels",
            "Biggest image (megapixels)",
            "Larger images are not decoded",
            Control::Text(settings.image_megapixels.to_string()),
        ),
        item(
            Section::Previews,
            "pdf_library",
            "PDF library folder",
            "Where pdfium is · empty looks in the usual places",
            Control::Text(settings.pdf_library.display().to_string()),
        ),
    ]
}

/// `theme.toml`'s preset, "dark" when it names none.
fn theme_preset(text: &str) -> String {
    toml::from_str::<toml::Table>(text)
        .ok()
        .and_then(|t| t.get("preset")?.as_str().map(str::to_owned))
        .unwrap_or_else(|| "dark".to_owned())
}

/// `theme.toml` switched to `preset`. Colors still at the dark default
/// would hide the preset, so they go; colors the user changed stay.
pub(crate) fn set_theme_preset(text: &str, preset: &str) -> Result<String, String> {
    let text = config_edit::set(text, &["preset"], Value::Str(preset.to_owned()))?;
    let default = theme::Palette::DEFAULT;
    config_edit::remove_where(&text, "colors", |name, value| {
        default
            .get(name)
            .is_some_and(|c| value.eq_ignore_ascii_case(&theme::to_hex(c)))
    })
}

/// The folder names to leave out of the index.
pub(super) fn skip_list(set: Option<&Vec<String>>) -> Vec<String> {
    set.cloned().unwrap_or_else(|| {
        ferrite_index::crawl::DEFAULT_SKIP
            .iter()
            .map(|s| (*s).to_owned())
            .collect()
    })
}

/// Plugin files with whether they are on, by name.
pub(super) fn plugin_files(on: &[String], off: &[String]) -> Vec<(String, bool)> {
    let mut files: Vec<_> = on
        .iter()
        .map(|f| (f.clone(), true))
        .chain(off.iter().map(|f| (f.clone(), false)))
        .collect();
    files.sort();
    files
}

/// `a; b` as a list.
fn split_list(text: &str) -> Vec<String> {
    text.split(';')
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The theme preset and the accent row for a `theme.toml` text.
pub(super) fn theme_choice(theme_text: &str) -> (String, Control) {
    (theme_preset(theme_text), accent_control(theme_text))
}

/// The accent row: the theme's own color, a few others, and the current
/// one if it is none of these.
fn accent_control(theme_text: &str) -> Control {
    let own = theme::Palette::preset(&theme_preset(theme_text))
        .unwrap_or(theme::Palette::DEFAULT)
        .ember;
    let mut options = vec![(String::new(), "Theme".to_owned(), own)];
    for (name, color) in theme::ACCENTS {
        options.push((theme::to_hex(*color), (*name).to_owned(), *color));
    }
    let now = theme::Palette::from_toml(theme_text).0.ember;
    let current = if now == own {
        String::new()
    } else {
        theme::to_hex(now)
    };
    if !options.iter().any(|(value, _, _)| *value == current) {
        options.push((current.clone(), current.clone(), now));
    }
    Control::Colors(options, current)
}

impl FerriteApp {
    /// Every row of the Settings view, from the current state. Runs each
    /// frame while the view is open, so it reads parsed state only.
    pub(super) fn settings_items(&self) -> Vec<Item> {
        let settings = &self.settings;
        let mut items = Vec::new();
        let mut languages = vec![("auto".to_owned(), "System".to_owned())];
        languages.extend(
            crate::i18n::LANGUAGES
                .iter()
                .map(|(code, name, _)| ((*code).to_owned(), (*name).to_owned())),
        );
        items.push(item(
            Section::General,
            "language",
            "Language",
            "System follows the display language",
            Control::Choice(languages, settings.ui.language.clone()),
        ));
        items.push(item(
            Section::General,
            "keys_style",
            "Key style",
            "Vim: letters move and act · Windows: File Explorer's keys",
            choice(
                &[("vim", "Vim"), ("windows", "Windows")],
                self.keymap.preset.id(),
            ),
        ));
        items.push(item(
            Section::General,
            "start_folder",
            "Start folder",
            "Opened when Ferrite starts without a folder · empty: where it was started",
            Control::Text(settings.general.start_folder.display().to_string()),
        ));
        items.push(item(
            Section::General,
            "single_instance",
            "One window",
            "Starting Ferrite again opens a tab here · applies at the next start",
            Control::Toggle(settings.general.single_instance),
        ));
        if Action::MakeDefaultFileManager.available() {
            items.push(item(
                Section::General,
                "default_manager",
                "Default file manager",
                "Which program opens folders and Win+E",
                Control::Buttons(vec![
                    ("make_default", "Ferrite".to_owned()),
                    ("restore_explorer", "File Explorer".to_owned()),
                ]),
            ));
        }
        items.push(item(
            Section::General,
            "run_commands",
            "Run programs from the path bar",
            "Typing cmd or \"code .\" starts it in the current folder",
            Control::Toggle(settings.path_bar.run_commands),
        ));
        items.push(item(
            Section::General,
            "verify_copies",
            "Verify copies",
            "Read every copied file back and compare (slower)",
            Control::Toggle(settings.copy.verify),
        ));
        items.push(item(
            Section::Appearance,
            "theme",
            "Theme",
            "Colors you set in theme.toml stay",
            choice(
                &[
                    ("dark", "Dark"),
                    ("light", "Light"),
                    ("high-contrast", "High contrast"),
                ],
                &self.theme_choice.0,
            ),
        ));
        items.push(item(
            Section::Appearance,
            "accent",
            "Accent color",
            "Current folder, carets and focus rings · any color: ember in theme.toml",
            self.theme_choice.1.clone(),
        ));
        let zoom = (self.ui_state.zoom_factor() * 100.0).round();
        items.push(item(
            Section::Appearance,
            "zoom",
            &format!("Zoom {zoom}%"),
            "Ctrl+= / Ctrl+- / Ctrl+0",
            Control::Buttons(vec![
                ("zoom_out", "−".to_owned()),
                ("zoom_reset", "100%".to_owned()),
                ("zoom_in", "+".to_owned()),
            ]),
        ));
        items.push(item(
            Section::Appearance,
            "size_bars",
            "Size bars",
            "Bars behind rows show each item's share of the folder",
            Control::Toggle(self.size_bars),
        ));
        if Action::ToggleSystemIcons.available() {
            items.push(item(
                Section::Appearance,
                "system_icons",
                "System file icons",
                "Off uses Ferrite's own icons",
                Control::Toggle(!self.ui_state.themed_icons),
            ));
        }
        items.extend(self.key_items());
        let roots: Vec<String> = settings
            .index
            .roots
            .iter()
            .map(|r| r.display().to_string())
            .collect();
        items.push(item(
            Section::Index,
            "roots",
            "Indexed folders",
            "Separate folders with ; · empty indexes your home folder",
            Control::Text(roots.join("; ")),
        ));
        items.push(item(
            Section::Index,
            "skip",
            "Skipped folder names",
            "Never indexed, separated with ; · empty goes back to the built-in list",
            Control::Text(self.index_skip.join("; ")),
        ));
        let indexing: Vec<String> = self
            .index_roots
            .iter()
            .map(|r| r.display().to_string())
            .collect();
        items.push(item(
            Section::Index,
            "index_status",
            "Status",
            &indexing.join("; "),
            Control::Info(self.index_state()),
        ));
        items.extend(preview_items(&settings.preview));
        if self.plugin_files.is_empty() {
            items.push(item(
                Section::Plugins,
                "plugins",
                "No plugins",
                "Put Lua files in the plugins folder of the config folder",
                Control::Info(String::new()),
            ));
        }
        for (file, on) in &self.plugin_files {
            items.push(item(
                Section::Plugins,
                "plugin",
                file,
                "",
                Control::Plugin(file.clone(), *on),
            ));
        }
        items.push(item(
            Section::Plugins,
            "reload_plugins",
            "Reload plugins",
            "",
            Control::Buttons(vec![("reload_plugins", "Reload".to_owned())]),
        ));
        items.push(item(
            Section::Advanced,
            "open_config",
            "Config folder",
            "theme.toml, keys.toml, config.toml and plugins/",
            Control::Buttons(vec![("open_config", "Open".to_owned())]),
        ));
        items.push(item(
            Section::Advanced,
            "log_level",
            "Log detail",
            "How much ferrite.log records",
            choice(
                &[
                    ("error", "Errors"),
                    ("warn", "Warnings"),
                    ("info", "Normal"),
                    ("debug", "Debug"),
                    ("trace", "Everything"),
                ],
                &settings.log.level.trim().to_ascii_lowercase(),
            ),
        ));
        items.push(item(
            Section::Advanced,
            "open_logs",
            "Log folder",
            "ferrite.log and crash reports",
            Control::Buttons(vec![("open_logs", "Open".to_owned())]),
        ));
        items.push(item(
            Section::Advanced,
            "reset",
            "Reset all settings",
            "Theme, keys and config go back to the defaults · the old files are kept as .bak",
            Control::Buttons(vec![("reset", "Reset".to_owned())]),
        ));
        items
    }

    /// How far the index is.
    fn index_state(&self) -> String {
        let status = &self.index_status;
        let count = super::format_count(status.records, "item", "items");
        if self.next_index.is_some() {
            format!("Indexing again · {count} searchable")
        } else if status.done {
            format!("Ready · {count}")
        } else if self.index.is_some() {
            format!("Indexing · {count} so far")
        } else {
            "Off".to_owned()
        }
    }

    /// Puts the three config files back to their defaults, keeping each old
    /// one next to it as `<name>.bak`.
    fn reset_settings(&mut self) {
        let dir = self.keys_file.as_ref().and_then(|k| k.parent());
        let dir = dir.map(std::path::Path::to_path_buf);
        for name in ["theme.toml", "keys.toml", "config.toml"] {
            if let (Some(dir), Some(old)) = (&dir, self.config_texts.get(name)) {
                drop(self.workers.submit(Command::WriteFile {
                    path: dir.join(format!("{name}.bak")),
                    bytes: old.clone().into_bytes(),
                }));
            }
            self.edit_config(name, |_| Ok(default_text(name)));
        }
        self.toasts
            .info("Settings reset · the old files are kept as .bak in the config folder");
    }

    /// Closes Settings and shows `dir`.
    fn leave_settings_for(&mut self, dir: std::path::PathBuf) {
        self.settings_view = None;
        self.explorer.navigate_to(dir, None);
    }

    fn key_items(&self) -> Vec<Item> {
        let bindings = self.keymap.bindings();
        let mut by_chord: HashMap<_, Vec<Action>> = HashMap::new();
        let mut by_action: HashMap<Action, Vec<_>> = HashMap::new();
        for b in bindings {
            by_chord.entry(b.chord).or_default().push(b.action);
            by_action.entry(b.action).or_default().push(b.chord);
        }
        Action::ALL
            .iter()
            .filter(|a| a.available())
            .map(|&action| {
                let mine = by_action.get(&action).map_or(&[][..], Vec::as_slice);
                let mut conflicts: Vec<String> = mine
                    .iter()
                    .flat_map(|chord| &by_chord[chord])
                    .filter(|other| **other != action)
                    .map(|other| other.title().to_owned())
                    .collect();
                conflicts.dedup();
                Item {
                    section: Section::Keys,
                    id: action.id(),
                    label: action.title().to_owned(),
                    hint: String::new(),
                    control: Control::Keys {
                        action,
                        chords: mine.iter().map(|c| c.label()).collect(),
                        conflicts,
                    },
                }
            })
            .collect()
    }

    /// Edits config file `name` with `edit`, applies the result now and
    /// saves it on a worker.
    fn edit_config(&mut self, name: &str, edit: impl FnOnce(&str) -> Result<String, String>) {
        let text = self
            .config_texts
            .get(name)
            .cloned()
            .unwrap_or_else(|| default_text(name));
        let text = match edit(&text) {
            Ok(t) => t,
            Err(err) => {
                self.toasts.error(format!("{name}: {err}"));
                return;
            }
        };
        self.apply_config(name, &text);
        if let Some(dir) = self.keys_file.as_ref().and_then(|k| k.parent()) {
            let path = dir.join(name);
            drop(self.workers.submit(Command::WriteFile {
                path,
                bytes: text.into_bytes(),
            }));
        }
    }

    pub(super) fn apply_setting(&mut self, change: Change) {
        let set = |path: &'static [&'static str], value: Value| {
            move |t: &str| config_edit::set(t, path, value)
        };
        match change {
            Change::Choose("language", code) => {
                self.edit_config("config.toml", set(&["ui", "language"], Value::Str(code)));
            }
            Change::Choose("keys_style", id) => {
                if let Some(preset) = Preset::from_id(&id) {
                    self.choose_preset(preset);
                }
            }
            Change::Choose("theme", preset) => {
                self.edit_config("theme.toml", |t| set_theme_preset(t, &preset));
            }
            Change::Choose("accent", color) => self.edit_config("theme.toml", |t| {
                if color.is_empty() {
                    config_edit::remove(t, &["colors", "ember"])
                } else {
                    config_edit::set(t, &["colors", "ember"], Value::Str(color))
                }
            }),
            Change::Choose("log_level", level) => {
                self.edit_config("config.toml", set(&["log", "level"], Value::Str(level)));
            }
            Change::Toggle("single_instance", on) => {
                self.edit_config(
                    "config.toml",
                    set(&["general", "single_instance"], Value::Bool(on)),
                );
            }
            Change::Text("start_folder", text) => {
                let folder = Value::Str(text.trim().to_owned());
                self.edit_config("config.toml", set(&["general", "start_folder"], folder));
            }
            Change::Text("skip", text) => {
                let names = split_list(&text);
                self.edit_config("config.toml", |t| {
                    if names.is_empty() {
                        config_edit::remove(t, &["index", "skip"])
                    } else {
                        config_edit::set(t, &["index", "skip"], Value::List(names))
                    }
                });
            }
            Change::Text(key @ ("text_kb" | "image_megapixels"), text) => {
                match text.trim().parse::<u32>() {
                    Ok(n) if n > 0 => self.edit_config("config.toml", |t| {
                        config_edit::set(t, &["preview", key], Value::Int(n.into()))
                    }),
                    _ => self
                        .toasts
                        .error(format!("“{}” is not a whole number above 0", text.trim())),
                }
            }
            Change::Text("pdf_library", text) => {
                let folder = Value::Str(text.trim().to_owned());
                self.edit_config("config.toml", set(&["preview", "pdf_library"], folder));
            }
            Change::Plugin(file, on) => {
                let name = file.trim_end_matches(".lua");
                self.edit_config("config.toml", |t| {
                    config_edit::set(t, &["plugins", name, "enabled"], Value::Bool(on))
                });
            }
            Change::Click("make_default") => self.dispatch(Action::MakeDefaultFileManager),
            Change::Click("restore_explorer") => self.dispatch(Action::RestoreFileExplorer),
            Change::Click("reset") => self.reset_settings(),
            Change::Click("open_logs") => {
                if let Some(dir) = ferrite_core::config::data_dir() {
                    self.leave_settings_for(dir.join("logs"));
                }
            }
            Change::Toggle("run_commands", on) => {
                self.edit_config(
                    "config.toml",
                    set(&["path_bar", "run_commands"], Value::Bool(on)),
                );
            }
            Change::Toggle("verify_copies", on) => {
                self.edit_config("config.toml", set(&["copy", "verify"], Value::Bool(on)));
            }
            Change::Toggle("size_bars", on) => {
                if on != self.size_bars {
                    self.dispatch(Action::ToggleSizeBars);
                }
            }
            Change::Toggle("system_icons", on) => {
                if on == self.ui_state.themed_icons {
                    self.dispatch(Action::ToggleSystemIcons);
                }
            }
            Change::Click("zoom_in") => self.dispatch(Action::ZoomIn),
            Change::Click("zoom_out") => self.dispatch(Action::ZoomOut),
            Change::Click("zoom_reset") => self.dispatch(Action::ZoomReset),
            Change::Text("roots", text) => {
                let roots = split_list(&text);
                self.edit_config("config.toml", set(&["index", "roots"], Value::List(roots)));
            }
            Change::Click("reload_plugins") => match &self.plugins {
                Some(host) => host.reload(),
                None => self.toasts.error("Plugins are off in this build"),
            },
            Change::Click("open_config") => {
                if let Some(dir) = self.keys_file.as_ref().and_then(|k| k.parent()) {
                    self.leave_settings_for(dir.to_path_buf());
                }
            }
            Change::Bind(action, chord) => {
                let chord = Value::List(vec![chord.to_config()]);
                self.edit_config("keys.toml", |t| {
                    config_edit::set(t, &["keys", action.id()], chord)
                });
            }
            Change::ResetKey(action) => {
                self.edit_config("keys.toml", |t| {
                    config_edit::remove(t, &["keys", action.id()])
                });
            }
            other => log::warn!("unhandled setting change {other:?}"),
        }
    }

    pub(super) fn settings_ui(&mut self, ctx: &egui::Context, screen: egui::Rect) {
        if self.settings_view.is_none() {
            return;
        }
        let items = self.settings_items();
        let Some(view) = &mut self.settings_view else {
            return;
        };
        match view.ui(ctx, screen, &items) {
            Outcome::Open => {}
            Outcome::Close => self.settings_view = None,
            Outcome::Change(change) => self.apply_setting(change),
        }
    }

    pub(super) fn open_settings(&mut self) {
        self.settings_view = Some(SettingsView::new());
    }
}
