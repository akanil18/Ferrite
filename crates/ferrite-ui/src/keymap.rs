//! Keyboard bindings. One table maps keys to actions; `keys.toml` will
//! override it in a later phase.

use egui::{InputState, Key, Modifiers};

/// Everything the keyboard can do (so far).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    MoveDown,
    MoveUp,
    PageDown,
    PageUp,
    First,
    Last,
    Parent,
    Open,
}

#[derive(Clone, Copy, Debug)]
pub struct Binding {
    pub key: Key,
    pub modifiers: Modifiers,
    pub action: Action,
}

#[derive(Clone, Debug)]
pub struct Keymap {
    bindings: Vec<Binding>,
}

impl Default for Keymap {
    fn default() -> Self {
        use Action::*;
        let plain = [
            (Key::J, MoveDown),
            (Key::ArrowDown, MoveDown),
            (Key::K, MoveUp),
            (Key::ArrowUp, MoveUp),
            (Key::H, Parent),
            (Key::ArrowLeft, Parent),
            (Key::Backspace, Parent),
            (Key::L, Open),
            (Key::ArrowRight, Open),
            (Key::Enter, Open),
            (Key::PageDown, PageDown),
            (Key::PageUp, PageUp),
            (Key::Home, First),
            (Key::End, Last),
        ];
        Self {
            bindings: plain
                .into_iter()
                .map(|(key, action)| Binding {
                    key,
                    modifiers: Modifiers::NONE,
                    action,
                })
                .collect(),
        }
    }
}

impl Keymap {
    pub fn bindings(&self) -> &[Binding] {
        &self.bindings
    }

    /// Consumes this frame's matching key presses (key repeat included) and
    /// returns the actions in binding order, one entry per press.
    pub fn take_actions(&self, input: &mut InputState) -> Vec<Action> {
        let mut actions = Vec::new();
        for b in &self.bindings {
            let presses = input.count_and_consume_key(b.modifiers, b.key);
            actions.extend(std::iter::repeat_n(b.action, presses));
        }
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn spec_keys_are_bound() {
        let map = Keymap::default();
        let bound = |key| {
            map.bindings()
                .iter()
                .find(|b| b.key == key)
                .map(|b| b.action)
        };
        assert_eq!(bound(Key::J), Some(Action::MoveDown));
        assert_eq!(bound(Key::K), Some(Action::MoveUp));
        assert_eq!(bound(Key::H), Some(Action::Parent));
        assert_eq!(bound(Key::L), Some(Action::Open));
        assert_eq!(bound(Key::Backspace), Some(Action::Parent));
        assert_eq!(bound(Key::Enter), Some(Action::Open));
    }

    #[test]
    fn no_key_is_bound_twice() {
        let map = Keymap::default();
        let mut seen = HashSet::new();
        for b in map.bindings() {
            assert!(seen.insert((b.key, b.modifiers)), "{:?} bound twice", b.key);
        }
    }
}
