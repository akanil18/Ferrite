//! The Settings view (`Ctrl+,`): the TOML settings as switches, choices
//! and key bindings, with search. The app lists the rows ([`Item`]) each
//! frame and applies the [`Change`] a row reports; every change is written
//! back to the TOML files, so files and UI never disagree.

use egui::{
    Color32, Context, Event, Id, Key, Modifiers, Rect, RichText, ScrollArea, TextEdit, pos2,
};

use crate::actions::Action;
use crate::keymap::Chord;
use crate::{finder, popup, theme};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    General,
    Appearance,
    Keys,
    Index,
    Previews,
    Plugins,
    Advanced,
}

impl Section {
    pub const ALL: [Section; 7] = [
        Section::General,
        Section::Appearance,
        Section::Keys,
        Section::Index,
        Section::Previews,
        Section::Plugins,
        Section::Advanced,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Section::General => "General",
            Section::Appearance => "Appearance",
            Section::Keys => "Keys",
            Section::Index => "Index",
            Section::Previews => "Previews",
            Section::Plugins => "Plugins",
            Section::Advanced => "Advanced",
        }
    }
}

/// How a row is edited.
#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    Toggle(bool),
    /// `(value, label)` options and the current value.
    Choice(Vec<(String, String)>, String),
    /// Like `Choice`, each label drawn in its color.
    Colors(Vec<(String, String, Color32)>, String),
    /// A plugin file, on or off.
    Plugin(String, bool),
    /// Free text, applied with Enter or on leaving the field.
    Text(String),
    /// Buttons: `(id, label)`.
    Buttons(Vec<(&'static str, String)>),
    /// A key binding: its chords and the actions sharing them.
    Keys {
        action: Action,
        chords: Vec<String>,
        conflicts: Vec<String>,
    },
    /// Read-only text.
    Info(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub section: Section,
    pub id: &'static str,
    pub label: String,
    pub hint: String,
    pub control: Control,
}

/// What a row asks the app to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Toggle(&'static str, bool),
    Choose(&'static str, String),
    Text(&'static str, String),
    Click(&'static str),
    Plugin(String, bool),
    Bind(Action, Chord),
    ResetKey(Action),
}

pub enum Outcome {
    Open,
    Close,
    Change(Change),
}

pub struct SettingsView {
    pub query: String,
    pub section: Section,
    /// The action waiting for a key press to bind.
    pub capturing: Option<Action>,
    /// The text row being edited and its unsaved text.
    draft: Option<(&'static str, String)>,
    /// Reset was clicked once; the second click does it.
    reset_armed: bool,
    /// In egui's time; `None` before the first frame.
    opened_at: Option<f64>,
}

impl Default for SettingsView {
    fn default() -> Self {
        Self::new()
    }
}

impl SettingsView {
    pub fn new() -> Self {
        Self {
            query: String::new(),
            section: Section::General,
            capturing: None,
            draft: None,
            reset_armed: false,
            opened_at: None,
        }
    }

    /// The rows shown: a search looks through every section.
    pub fn visible<'a>(&self, items: &'a [Item]) -> Vec<&'a Item> {
        let q = self.query.trim().to_lowercase();
        items
            .iter()
            .filter(|i| {
                if q.is_empty() {
                    return i.section == self.section;
                }
                let words = format!("{} {} {}", i.section.title(), i.label, i.hint).to_lowercase();
                q.split_whitespace().all(|w| words.contains(w))
            })
            .collect()
    }

    /// A key press while capturing becomes the action's new chord.
    pub fn capture(&mut self, events: &[Event]) -> Option<Outcome> {
        let action = self.capturing?;
        for event in events {
            // Ctrl+C/X/V arrive as clipboard events, not key presses.
            let (key, modifiers) = match event {
                Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => (key, *modifiers),
                Event::Copy => (&Key::C, Modifiers::COMMAND),
                Event::Cut => (&Key::X, Modifiers::COMMAND),
                Event::Paste(_) => (&Key::V, Modifiers::COMMAND),
                _ => continue,
            };
            self.capturing = None;
            if *key == Key::Escape {
                return Some(Outcome::Open);
            }
            return Some(Outcome::Change(Change::Bind(
                action,
                chord_of(*key, modifiers),
            )));
        }
        None
    }

    pub fn ui(&mut self, ctx: &Context, screen: Rect, items: &[Item]) -> Outcome {
        if self.capturing.is_some() {
            let events = ctx.input_mut(|i| std::mem::take(&mut i.events));
            if let Some(outcome) = self.capture(&events) {
                return outcome;
            }
        } else if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            return Outcome::Close;
        }
        let first_frame = self.opened_at.is_none();
        let opened_at = *self.opened_at.get_or_insert_with(|| ctx.input(|i| i.time));
        let width = (theme::PALETTE_WIDTH * 1.6).min(screen.width() - 40.0);
        let top = pos2(screen.center().x, screen.top() + screen.height() * 0.08);
        let height = (screen.height() * 0.7).max(200.0);
        let mut outcome = Outcome::Open;
        popup::show(
            ctx,
            Id::new("ferrite_settings"),
            top,
            width,
            opened_at,
            |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("  Settings")
                            .font(theme::ui_bold_font(theme::TITLE_FONT_SIZE))
                            .color(theme::text()),
                    );
                    ui.add_space(16.0);
                    let search = TextEdit::singleline(&mut self.query)
                        .hint_text("Search settings")
                        .desired_width(f32::INFINITY);
                    let response = ui.add(search);
                    if first_frame {
                        response.request_focus();
                    }
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    for s in Section::ALL {
                        let on = s == self.section && self.query.is_empty();
                        if ui.selectable_label(on, s.title()).clicked() {
                            self.section = s;
                            self.query.clear();
                        }
                    }
                });
                finder::divider(ui);
                ScrollArea::vertical()
                    .max_height(height)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        let rows = self.visible(items);
                        if rows.is_empty() {
                            ui.label(
                                RichText::new("  No setting matches").color(theme::text_dim()),
                            );
                        }
                        for item in rows {
                            if let Some(change) = self.row(ui, item) {
                                outcome = Outcome::Change(change);
                            }
                        }
                    });
                finder::divider(ui);
                let footer = match self.capturing {
                    Some(a) => format!("Press the new key for “{}” · Esc cancels", a.title()),
                    None => "Changes are saved to the TOML files in the config folder · Esc closes"
                        .to_owned(),
                };
                ui.label(
                    RichText::new(footer)
                        .font(theme::mono_font(theme::STATUS_FONT_SIZE))
                        .color(theme::text_dim()),
                );
            },
        );
        outcome
    }

    fn row(&mut self, ui: &mut egui::Ui, item: &Item) -> Option<Change> {
        let mut change = None;
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(&item.label)
                    .font(theme::ui_font(theme::ROW_FONT_SIZE))
                    .color(theme::text()),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                change = self.control(ui, item);
            });
        });
        if !item.hint.is_empty() {
            ui.label(
                RichText::new(&item.hint)
                    .font(theme::mono_font(theme::STATUS_FONT_SIZE))
                    .color(theme::text_dim()),
            );
        }
        change
    }

    fn control(&mut self, ui: &mut egui::Ui, item: &Item) -> Option<Change> {
        match &item.control {
            Control::Toggle(on) => off_on(ui, *on).map(|value| Change::Toggle(item.id, value)),
            Control::Choice(options, current) => {
                let mut picked = None;
                for (value, label) in options.iter().rev() {
                    if ui.selectable_label(value == current, label).clicked() && value != current {
                        picked = Some(Change::Choose(item.id, value.clone()));
                    }
                }
                picked
            }
            Control::Colors(options, current) => {
                let mut picked = None;
                for (value, label, color) in options.iter().rev() {
                    let on = value == current;
                    let color = if on { theme::text() } else { *color };
                    let label = RichText::new(label).color(color);
                    if ui.selectable_label(value == current, label).clicked() && value != current {
                        picked = Some(Change::Choose(item.id, value.clone()));
                    }
                }
                picked
            }
            Control::Plugin(file, on) => {
                off_on(ui, *on).map(|value| Change::Plugin(file.clone(), value))
            }
            Control::Text(saved) => {
                let mut text = match &self.draft {
                    Some((id, draft)) if *id == item.id => draft.clone(),
                    _ => saved.clone(),
                };
                let response = ui.add(
                    TextEdit::singleline(&mut text)
                        .id_salt(item.id)
                        .desired_width(ui.available_width() * 0.6),
                );
                if response.lost_focus() {
                    self.draft = None;
                    return (text != *saved).then_some(Change::Text(item.id, text));
                }
                if response.has_focus() {
                    self.draft = Some((item.id, text));
                }
                None
            }
            Control::Buttons(buttons) => {
                let mut clicked = None;
                for (id, label) in buttons.iter().rev() {
                    let ask = *id == "reset" && !self.reset_armed;
                    let label = if *id == "reset" && self.reset_armed {
                        "Click again to reset"
                    } else {
                        label
                    };
                    if ui.button(label).clicked() {
                        self.reset_armed = ask;
                        if !ask {
                            clicked = Some(Change::Click(id));
                        }
                    }
                }
                clicked
            }
            Control::Keys {
                action,
                chords,
                conflicts,
            } => {
                let mut out = None;
                if ui.small_button("default").clicked() {
                    out = Some(Change::ResetKey(*action));
                }
                let text = if self.capturing == Some(*action) {
                    "press a key…".to_owned()
                } else if chords.is_empty() {
                    "none".to_owned()
                } else {
                    chords.join(", ")
                };
                if ui
                    .button(RichText::new(text).font(theme::mono_font(theme::STATUS_FONT_SIZE)))
                    .clicked()
                {
                    self.capturing = Some(*action);
                }
                if !conflicts.is_empty() {
                    ui.label(
                        RichText::new(format!("also {}", conflicts.join(", ")))
                            .font(theme::mono_font(theme::STATUS_FONT_SIZE))
                            .color(theme::peach()),
                    );
                }
                out
            }
            Control::Info(text) => {
                ui.label(RichText::new(text).color(theme::text_dim()));
                None
            }
        }
    }
}

/// `Off On` with the current one highlighted (drawn right to left).
/// Returns the new value when the other one is clicked.
fn off_on(ui: &mut egui::Ui, on: bool) -> Option<bool> {
    let to_on = ui.selectable_label(on, "On").clicked();
    let to_off = ui.selectable_label(!on, "Off").clicked();
    match on {
        true if to_off => Some(false),
        false if to_on => Some(true),
        _ => None,
    }
}

/// The chord for a pressed key; Ctrl and Cmd both mean "ctrl".
pub fn chord_of(key: Key, m: Modifiers) -> Chord {
    let mut modifiers = Modifiers::NONE;
    if m.ctrl || m.command || m.mac_cmd {
        modifiers |= Modifiers::COMMAND;
    }
    if m.shift {
        modifiers |= Modifiers::SHIFT;
    }
    if m.alt {
        modifiers |= Modifiers::ALT;
    }
    Chord { key, modifiers }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(section: Section, label: &str) -> Item {
        Item {
            section,
            id: "x",
            label: label.into(),
            hint: String::new(),
            control: Control::Toggle(true),
        }
    }

    #[test]
    fn search_spans_sections_and_capture_binds_the_next_key() {
        let items = [
            item(Section::General, "Verify copies"),
            item(Section::Keys, "Copy"),
            item(Section::Appearance, "Theme"),
        ];
        let mut view = SettingsView::new();
        assert_eq!(view.visible(&items).len(), 1);
        view.query = "cop".into();
        assert_eq!(view.visible(&items).len(), 2);
        view.query = "keys cop".into();
        assert_eq!(view.visible(&items)[0].label, "Copy");

        view.capturing = Some(Action::Copy);
        let key = |key, modifiers| Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        let ctrl = Modifiers {
            ctrl: true,
            command: true,
            ..Modifiers::NONE
        };
        let Some(Outcome::Change(Change::Bind(a, chord))) = view.capture(&[key(Key::D, ctrl)])
        else {
            panic!("no binding");
        };
        assert_eq!((a, chord), (Action::Copy, Chord::parse("ctrl+d").unwrap()));
        assert!(view.capturing.is_none());
        view.capturing = Some(Action::Copy);
        let Some(Outcome::Change(Change::Bind(_, chord))) = view.capture(&[Event::Cut]) else {
            panic!("no binding");
        };
        assert_eq!(chord, Chord::parse("ctrl+x").unwrap());
        view.capturing = Some(Action::Copy);
        assert!(matches!(
            view.capture(&[key(Key::Escape, Modifiers::NONE)]),
            Some(Outcome::Open)
        ));
        assert!(view.capturing.is_none());
    }

    /// Draws one frame at `time` with `events`.
    fn frame(
        ctx: &Context,
        view: &mut SettingsView,
        items: &[Item],
        time: f64,
        events: Vec<Event>,
    ) -> Outcome {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0));
        let input = egui::RawInput {
            screen_rect: Some(screen),
            time: Some(time),
            events,
            ..Default::default()
        };
        let mut outcome = Outcome::Open;
        let _ = ctx.run_ui(input, |ui| outcome = view.ui(ui.ctx(), screen, items));
        outcome
    }

    #[test]
    fn a_text_row_keeps_focus_and_applies_on_enter() {
        let ctx = Context::default();
        theme::apply(&ctx);
        let items = [Item {
            section: Section::General,
            id: "folder",
            label: "Folder".into(),
            hint: String::new(),
            control: Control::Text("a".into()),
        }];
        let mut view = SettingsView::new();
        frame(&ctx, &mut view, &items, 0.0, vec![]);
        let tab = |pressed| Event::Key {
            key: Key::Tab,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        // Tab from the search box, past the section names, to the field.
        let mut time = 0.1;
        for _ in 0..Section::ALL.len() + 1 {
            frame(&ctx, &mut view, &items, time, vec![tab(true), tab(false)]);
            time += 0.1;
        }
        frame(&ctx, &mut view, &items, time, vec![]);
        frame(
            &ctx,
            &mut view,
            &items,
            time + 0.1,
            vec![Event::Text("b".into())],
        );
        assert!(
            view.query.is_empty(),
            "the search box must not take focus back"
        );
        let enter = Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let Outcome::Change(change) = frame(&ctx, &mut view, &items, time + 0.2, vec![enter])
        else {
            panic!("Enter did not apply the text");
        };
        assert_eq!(change, Change::Text("folder", "ab".into()));
        // Fully faded in once the animation is over.
        assert_eq!(
            crate::popup::open_progress(&ctx, view.opened_at.unwrap()),
            1.0
        );
    }
}
