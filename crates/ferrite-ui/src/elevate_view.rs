//! What happens after a file operation fails for lack of rights: "Retry as
//! administrator?" for access denied (Windows), and which program holds a
//! file that is in use. The elevated run and the Restart Manager lookup
//! happen on helper threads.

use std::sync::Arc;

use crossbeam_channel::Receiver;
use egui::{Context, Rect};
use ferrite_core::elevate::{self, Problem};
use ferrite_core::ops::Op;

use crate::confirm::{self, Confirm};

pub enum Event {
    /// The elevated run of `ops` finished.
    Done {
        ops: Vec<Op>,
        result: Result<(), String>,
    },
    /// Who holds the files of a batch that failed because one was in use.
    Holders(String),
}

#[derive(Default)]
pub struct ElevateFlow {
    offer: Option<(Confirm, Vec<Op>)>,
    rx: Option<Receiver<Event>>,
}

type Waker = Arc<dyn Fn() + Send + Sync>;

impl ElevateFlow {
    /// The dialog is open (it reads its own keys).
    pub fn is_open(&self) -> bool {
        self.offer.is_some()
    }

    /// An elevated run is going.
    pub fn busy(&self) -> bool {
        self.rx.is_some()
    }

    /// A batch failed with `message`: offer to retry it as administrator
    /// when access was denied, or look up who holds a file in use.
    pub fn failed(&mut self, message: &str, ops: Vec<Op>, waker: Waker) {
        if ops.is_empty() || self.busy() {
            return;
        }
        match elevate::problem(message) {
            Some(Problem::Denied) if elevate::SUPPORTED => {
                let detail = format!(
                    "{message}\n\nWindows needs administrator permission for this. \
                     Ferrite will ask for it, then run the operation again (it can be undone)."
                );
                self.offer = Some((
                    Confirm::new("Retry as administrator?".to_owned(), detail)
                        .yes_label("Retry (Y)"),
                    ops,
                ));
            }
            Some(Problem::InUse) if elevate::SUPPORTED => {
                let paths: Vec<_> = ops.iter().flat_map(elevate::paths_of).collect();
                self.spawn(waker, move || {
                    Event::Holders(format!(
                        "Couldn't finish: {}",
                        elevate::in_use_text(&elevate::who_holds(&paths))
                    ))
                });
            }
            _ => {}
        }
    }

    fn spawn(&mut self, waker: Waker, work: impl FnOnce() -> Event + Send + 'static) {
        let (tx, rx) = crossbeam_channel::bounded(1);
        let spawned = std::thread::Builder::new()
            .name("ferrite-elevate".into())
            .spawn(move || {
                let _ = tx.send(work());
                waker();
            });
        if spawned.is_ok() {
            self.rx = Some(rx);
        }
    }

    pub fn ui(&mut self, ctx: &Context, screen: Rect, waker: Waker) {
        let Some((view, _)) = &mut self.offer else {
            return;
        };
        match view.ui(ctx, screen) {
            confirm::Outcome::Open => {}
            confirm::Outcome::No => self.offer = None,
            confirm::Outcome::Yes => {
                if let Some((_, ops)) = self.offer.take() {
                    self.spawn(waker, move || {
                        let result = elevate::run_elevated(&ops);
                        Event::Done { ops, result }
                    });
                }
            }
        }
    }

    pub fn pump(&mut self) -> Option<Event> {
        let event = self.rx.as_ref()?.try_recv().ok()?;
        self.rx = None;
        Some(event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    fn ops() -> Vec<Op> {
        vec![Op::CreateDir {
            path: PathBuf::from("C:/Program Files/x"),
        }]
    }

    #[test]
    fn access_denied_offers_a_retry_and_other_errors_dont() {
        let mut flow = ElevateFlow::default();
        let waker: Waker = Arc::new(|| {});
        flow.failed(
            "Create x: not found (os error 2)",
            ops(),
            Arc::clone(&waker),
        );
        assert!(!flow.is_open());
        let denied = if cfg!(windows) { 5 } else { 13 };
        flow.failed(
            &format!("Create x: denied (os error {denied})"),
            ops(),
            waker,
        );
        assert_eq!(flow.is_open(), elevate::SUPPORTED);
    }

    #[test]
    fn in_use_reports_who_holds_it() {
        if !elevate::SUPPORTED {
            return;
        }
        let mut flow = ElevateFlow::default();
        flow.failed("Move a: in use (os error 32)", ops(), Arc::new(|| {}));
        let deadline = Instant::now() + Duration::from_secs(10);
        let event = loop {
            if let Some(e) = flow.pump() {
                break e;
            }
            assert!(Instant::now() < deadline, "no answer");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(matches!(event, Event::Holders(text) if text.contains("open in")));
    }
}
