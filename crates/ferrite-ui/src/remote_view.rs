//! Asks what a connection to a server needs: its password, access keys, or
//! whether a server seen for the first time is the right one.

use egui::{Context, Rect};
use ferrite_core::remote::{self, Question};

use crate::confirm::{self, Confirm};
use crate::prompt::{self, Prompt};

enum View {
    Secret(Prompt),
    Trust(Confirm),
}

#[derive(Default)]
pub struct RemoteAsk {
    open: Option<(Question, View)>,
}

/// What the user did with the question.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Answered,
    Dismissed,
}

fn view_of(question: &Question) -> View {
    match question {
        Question::Password { server, rejected } => View::Secret(
            Prompt::new(
                "Password…",
                String::new(),
                hint(server, *rejected, "Wrong password"),
            )
            .secret(),
        ),
        Question::AccessKeys { server, rejected } => View::Secret(
            Prompt::new(
                "Access key ID and secret key, with a space between…",
                String::new(),
                hint(server, *rejected, "The server did not accept these keys"),
            )
            .secret(),
        ),
        Question::TrustHost {
            server,
            fingerprint,
        } => View::Trust(
            Confirm::new(
                format!("Is this the right server for {server}?"),
                format!(
                    "Ferrite has not connected to it before. Its key is\n{fingerprint}\n\n\
                     Compare it with the one its owner gave you. If you connect, it is \
                     remembered in ~/.ssh/known_hosts."
                ),
            )
            .yes_label("Connect (Y)"),
        ),
    }
}

fn hint(server: &str, rejected: bool, why: &str) -> String {
    let what = format!("{server}   ·   kept in the system's password store");
    if rejected {
        format!("{why}. Try again   ·   {what}")
    } else {
        what
    }
}

impl RemoteAsk {
    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// Takes the next question, if `may_open` (nothing else is asking for
    /// the keyboard). While one is open, repeats of it are dropped: two
    /// folders of one server ask the same.
    pub fn pump(&mut self, may_open: bool) {
        if !may_open && self.open.is_none() {
            return;
        }
        let Some(connector) = remote::connector() else {
            return;
        };
        if let Some((open, _)) = &self.open {
            connector.forget(open);
        } else if let Some(question) = connector.question() {
            self.show(question);
        }
    }

    pub fn show(&mut self, question: Question) {
        let view = view_of(&question);
        self.open = Some((question, view));
    }

    pub fn ui(&mut self, ctx: &Context, screen: Rect) -> Option<Outcome> {
        let (question, view) = self.open.as_mut()?;
        let answer = match view {
            View::Secret(prompt) => match prompt.ui(ctx, screen) {
                prompt::Outcome::Open => return None,
                prompt::Outcome::Close => None,
                prompt::Outcome::Submit(text) => Some(text),
            },
            View::Trust(confirm) => match confirm.ui(ctx, screen) {
                confirm::Outcome::Open => return None,
                confirm::Outcome::No => None,
                confirm::Outcome::Yes => Some("yes".to_owned()),
            },
        };
        let outcome = match (answer, remote::connector()) {
            (Some(text), Some(connector)) => {
                connector.answer(question, &text);
                Outcome::Answered
            }
            _ => Outcome::Dismissed,
        };
        self.open = None;
        Some(outcome)
    }
}
