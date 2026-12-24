//! The New menu: folder, shortcut to the selection, and every kind of file
//! from [`ferrite_core::new_file`]. The registry is read once, on a thread.

use crossbeam_channel::Receiver;
use egui::{Context, Rect};
use ferrite_core::new_file::{self, NewKind};

use crate::palette::{Outcome, Picker};

/// What the New menu makes.
#[derive(Clone, Debug, PartialEq)]
pub enum Choice {
    Folder,
    Shortcut,
    File(NewKind),
}

/// The kinds of new file, built-ins until the registry has been read.
pub struct NewKinds {
    kinds: Vec<NewKind>,
    loading: Option<Receiver<Vec<NewKind>>>,
    started: bool,
}

impl Default for NewKinds {
    fn default() -> Self {
        Self {
            kinds: new_file::builtin(),
            loading: None,
            started: false,
        }
    }
}

impl NewKinds {
    /// Starts reading the registered kinds (once).
    pub fn load(&mut self) {
        if std::mem::replace(&mut self.started, true) {
            return;
        }
        let (tx, rx) = crossbeam_channel::bounded(1);
        let spawned = std::thread::Builder::new()
            .name("ferrite-new-kinds".into())
            .spawn(move || drop(tx.send(new_file::all())));
        if spawned.is_ok() {
            self.loading = Some(rx);
        }
    }

    /// The kinds known so far.
    pub fn get(&mut self) -> &[NewKind] {
        if let Some(kinds) = self.loading.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.kinds = kinds;
            self.loading = None;
        }
        &self.kinds
    }

    /// Text documents: the first built-in kind.
    pub fn text(&self) -> NewKind {
        new_file::builtin().remove(0)
    }
}

/// The open New menu.
pub struct NewMenu {
    picker: Picker<usize>,
    /// The selection's name, offered as "Shortcut to …".
    shortcut_to: Option<String>,
}

impl NewMenu {
    pub fn new(shortcut_to: Option<String>) -> Self {
        Self {
            picker: Picker::new("New…"),
            shortcut_to,
        }
    }

    fn choices(&self, kinds: &[NewKind]) -> Vec<(Choice, String)> {
        let mut out = vec![(Choice::Folder, "Folder".to_owned())];
        if let Some(name) = &self.shortcut_to {
            out.push((Choice::Shortcut, format!("Shortcut to {name}")));
        }
        out.extend(
            kinds
                .iter()
                .map(|k| (Choice::File(k.clone()), format!("{}  ({})", k.name, k.ext))),
        );
        out
    }

    /// `None` while open; `Some(None)` when closed, `Some(Some(_))` when a
    /// choice was made.
    pub fn ui(&mut self, ctx: &Context, screen: Rect, kinds: &[NewKind]) -> Option<Option<Choice>> {
        let choices = self.choices(kinds);
        let items: Vec<(usize, String)> = choices
            .iter()
            .enumerate()
            .map(|(i, (_, title))| (i, title.clone()))
            .collect();
        match self.picker.ui(ctx, screen, &items, |_| None) {
            Outcome::Open => None,
            Outcome::Close => Some(None),
            Outcome::Run(i) => Some(choices.get(i).map(|(c, _)| c.clone())),
        }
    }
}
