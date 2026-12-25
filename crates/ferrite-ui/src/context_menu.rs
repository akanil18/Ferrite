//! The right-click menu (also `Shift+F10`): Ferrite actions for the
//! selected items or the folder, each with its shortcut, and on Windows
//! "Show more options" for the shell's own menu.

use egui::{Align2, Area, Context, Id, Key, Modifiers, Order, Pos2, Rect, Sense, pos2, vec2};

use crate::keymap::{Action, Keymap};
use crate::{palette, popup, theme};

const WIDTH: f32 = 280.0;
const ROW: f32 = 30.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    Action(Action),
    /// A plugin command, by its index in [`ContextMenu::plugins`].
    Plugin(usize),
    /// The Windows shell menu.
    More,
    Separator,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Open,
    Close,
    Run(Action),
    /// Run this plugin command.
    Plugin(String),
    /// Show the shell menu.
    More,
}

pub struct ContextMenu {
    pub pos: Pos2,
    /// On the selected items (else the folder's empty space).
    pub on_items: bool,
    pub entries: Vec<Entry>,
    /// Plugin commands shown: (id, title).
    pub plugins: Vec<(String, String)>,
    selected: Option<usize>,
    opened_at: Option<f64>,
    /// The frame it opened in: that click must not close it.
    first_frame: bool,
}

impl ContextMenu {
    pub fn new(pos: Pos2, on_items: bool, archive: bool) -> Self {
        let a = Entry::Action;
        let mut entries = if on_items {
            let mut e = vec![a(Action::Open), a(Action::OpenWith), Entry::Separator];
            e.extend([a(Action::Cut), a(Action::Copy), a(Action::Paste)]);
            e.extend([Entry::Separator, a(Action::Rename), a(Action::Trash)]);
            e.extend([Entry::Separator, a(Action::CopyPath), a(Action::Compress)]);
            if archive {
                e.push(a(Action::ExtractHere));
            }
            e.extend([
                a(Action::Tag),
                a(Action::Share),
                a(Action::SendTo),
                a(Action::KeepOnDevice),
                a(Action::FreeUpSpace),
                a(Action::PinFolder),
                a(Action::ShowInSystem),
                a(Action::PreviousVersions),
                a(Action::Properties),
            ]);
            e
        } else {
            vec![
                a(Action::NewFolder),
                a(Action::NewFile),
                a(Action::Paste),
                Entry::Separator,
                a(Action::SelectAll),
                a(Action::SortMenu),
                a(Action::Refresh),
                Entry::Separator,
                a(Action::ToggleTerminal),
                a(Action::PinFolder),
                a(Action::ShowInSystem),
                a(Action::Properties),
            ]
        };
        if ferrite_core::shell_menu::SUPPORTED {
            entries.extend([Entry::Separator, Entry::More]);
        }
        entries.retain(|e| match e {
            Entry::Action(action) => action.available(),
            _ => true,
        });
        Self {
            pos,
            on_items,
            entries,
            plugins: Vec::new(),
            selected: None,
            opened_at: None,
            first_frame: true,
        }
    }

    /// Adds plugin commands (id, title) after Ferrite's own entries.
    pub fn with_plugins(mut self, plugins: Vec<(String, String)>) -> Self {
        if plugins.is_empty() {
            return self;
        }
        let at = self
            .entries
            .iter()
            .position(|e| *e == Entry::More)
            .map_or(self.entries.len(), |i| i - 1);
        let mut add = vec![Entry::Separator];
        add.extend((0..plugins.len()).map(Entry::Plugin));
        self.entries.splice(at..at, add);
        self.plugins = plugins;
        self
    }

    fn title(&self, entry: Entry) -> &str {
        match entry {
            Entry::Plugin(i) => self.plugins.get(i).map_or("", |(_, t)| t.as_str()),
            Entry::Action(Action::ToggleTerminal) => {
                crate::i18n::tr("menu.open_terminal_here", "Open terminal here")
            }
            Entry::Action(Action::Properties) if !self.on_items => {
                crate::i18n::tr("menu.folder_properties", "Folder properties")
            }
            Entry::Action(action) => action.title(),
            Entry::More => crate::i18n::tr("menu.show_more_options", "Show more options"),
            Entry::Separator => "",
        }
    }

    /// Moves the keyboard selection by `delta`, skipping separators.
    fn step(&mut self, delta: isize) {
        let n = self.entries.len() as isize;
        if n == 0 {
            return;
        }
        let mut i = self
            .selected
            .map_or(if delta > 0 { -1 } else { n }, |s| s as isize);
        for _ in 0..n {
            i = (i + delta).rem_euclid(n);
            if self.entries[i as usize] != Entry::Separator {
                self.selected = Some(i as usize);
                return;
            }
        }
    }

    fn outcome(&self, entry: Entry) -> Outcome {
        match entry {
            Entry::Action(action) => Outcome::Run(action),
            Entry::Plugin(i) => self
                .plugins
                .get(i)
                .map_or(Outcome::Open, |(id, _)| Outcome::Plugin(id.clone())),
            Entry::More => Outcome::More,
            Entry::Separator => Outcome::Open,
        }
    }

    pub fn ui(&mut self, ctx: &Context, screen: Rect, keymap: &Keymap) -> Outcome {
        let now = ctx.input(|i| i.time);
        let opened_at = *self.opened_at.get_or_insert(now);
        let first = std::mem::take(&mut self.first_frame);
        let (esc, enter, down, up) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::Escape),
                i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::ArrowDown)
                    | i.consume_key(Modifiers::NONE, Key::J),
                i.consume_key(Modifiers::NONE, Key::ArrowUp)
                    | i.consume_key(Modifiers::NONE, Key::K),
            )
        });
        if esc {
            return Outcome::Close;
        }
        if down {
            self.step(1);
        }
        if up {
            self.step(-1);
        }
        if enter && let Some(i) = self.selected {
            return self.outcome(self.entries[i]);
        }

        let height: f32 = self
            .entries
            .iter()
            .map(|e| if *e == Entry::Separator { 9.0 } else { ROW })
            .sum::<f32>()
            + 20.0;
        // Keep it on screen: open up or left near the edges.
        let mut pos = self.pos;
        if pos.x + WIDTH > screen.right() - 8.0 {
            pos.x = (pos.x - WIDTH).max(screen.left() + 8.0);
        }
        if pos.y + height > screen.bottom() - 8.0 {
            pos.y = (pos.y - height).max(screen.top() + 8.0);
        }
        let t = popup::open_progress(ctx, opened_at);
        let mut picked = None;
        let response = Area::new(Id::new("ferrite_context_menu"))
            .order(Order::Foreground)
            .fixed_pos(pos)
            .show(ctx, |ui| {
                ui.set_opacity(t);
                ui.set_width(WIDTH);
                popup::frame().show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for (i, entry) in self.entries.clone().into_iter().enumerate() {
                        if entry == Entry::Separator {
                            let (rect, _) = ui.allocate_exact_size(
                                vec2(ui.available_width(), 9.0),
                                Sense::hover(),
                            );
                            ui.painter().hline(
                                rect.x_range(),
                                rect.center().y,
                                egui::Stroke::new(1.0, theme::with_opacity(theme::text(), 0.07)),
                            );
                            continue;
                        }
                        let (rect, response) =
                            ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
                        if response.hovered() {
                            self.selected = Some(i);
                        }
                        if self.selected == Some(i) {
                            ui.painter()
                                .rect_filled(rect, theme::ROW_RADIUS, theme::selection());
                        }
                        ui.painter().text(
                            pos2(rect.left() + 10.0, rect.center().y),
                            Align2::LEFT_CENTER,
                            self.title(entry).to_owned(),
                            theme::ui_font(theme::ROW_FONT_SIZE - 1.5),
                            theme::text(),
                        );
                        let hint = match entry {
                            Entry::Action(action) => palette::shortcut_label(keymap, &action),
                            Entry::More => Some("▸".to_owned()),
                            Entry::Plugin(_) => Some("plugin".to_owned()),
                            Entry::Separator => None,
                        };
                        if let Some(hint) = hint {
                            ui.painter().text(
                                pos2(rect.right() - 10.0, rect.center().y),
                                Align2::RIGHT_CENTER,
                                hint,
                                theme::mono_font(theme::STATUS_FONT_SIZE - 1.0),
                                theme::text_dim(),
                            );
                        }
                        if response.clicked() {
                            picked = Some(entry);
                        }
                    }
                });
            });
        if let Some(entry) = picked {
            return self.outcome(entry);
        }
        // A click anywhere else closes it.
        let outside = ctx.input(|i| {
            (i.pointer.primary_pressed() || i.pointer.secondary_pressed())
                && i.pointer
                    .interact_pos()
                    .is_some_and(|p| !response.response.rect.contains(p))
        });
        if outside && !first {
            return Outcome::Close;
        }
        Outcome::Open
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menus_list_available_actions_and_skip_separators() {
        let items = ContextMenu::new(Pos2::ZERO, true, true);
        assert!(items.entries.contains(&Entry::Action(Action::Trash)));
        assert!(items.entries.contains(&Entry::Action(Action::ExtractHere)));
        assert_eq!(
            items.entries.contains(&Entry::More),
            ferrite_core::shell_menu::SUPPORTED
        );
        let folder = ContextMenu::new(Pos2::ZERO, false, false);
        assert!(folder.entries.contains(&Entry::Action(Action::NewFolder)));
        assert!(!folder.entries.contains(&Entry::Action(Action::Trash)));

        let mut menu = ContextMenu::new(Pos2::ZERO, true, false);
        menu.step(1);
        assert_eq!(menu.selected, Some(0));
        menu.step(1);
        menu.step(1);
        let at = menu.selected.unwrap();
        assert_ne!(menu.entries[at], Entry::Separator);
        menu.step(-1);
        menu.step(-1);
        menu.step(-1);
        assert_ne!(menu.entries[menu.selected.unwrap()], Entry::Separator);
    }
}
