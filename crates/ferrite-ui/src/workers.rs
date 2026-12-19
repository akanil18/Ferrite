//! Bridge between the UI thread and background jobs.
//!
//! The UI sends a [`Command`] and gets a [`JobHandle`] back; the job runs on
//! its own thread and reports through [`Event`]s, waking the UI as it goes.
//! Dropping the handle cancels the job.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender};
use ferrite_core::jobs::{CancelToken, JobHandle};
use ferrite_core::listing::{self, ListingMsg};
use ferrite_preview::text::{self, Preview};

pub type JobId = u64;

/// Work the UI asks for.
#[derive(Clone, Debug)]
pub enum Command {
    ListDir(PathBuf),
    PreviewText(PathBuf),
}

/// Results coming back to the UI.
#[derive(Debug)]
pub enum Event {
    Listing { job: JobId, msg: ListingMsg },
    Preview { job: JobId, preview: Preview },
}

type Waker = Arc<dyn Fn() + Send + Sync>;

pub struct Workers {
    tx: Sender<Event>,
    rx: Receiver<Event>,
    waker: Waker,
    next_id: JobId,
}

impl Workers {
    /// `waker` is called after every event is sent, e.g. to request a repaint.
    pub fn new(waker: impl Fn() + Send + Sync + 'static) -> Self {
        let (tx, rx) = crossbeam_channel::unbounded();
        Self {
            tx,
            rx,
            waker: Arc::new(waker),
            next_id: 0,
        }
    }

    /// Starts a job. Keep the handle for as long as the result is wanted.
    pub fn submit(&mut self, command: Command) -> JobHandle {
        self.next_id += 1;
        let job = self.next_id;
        let token = CancelToken::new();
        let ctx = JobContext {
            job,
            token: token.clone(),
            tx: self.tx.clone(),
            waker: Arc::clone(&self.waker),
        };
        let spawned = std::thread::Builder::new()
            .name(format!("ferrite-job-{job}"))
            .spawn(move || ctx.run(command));
        if let Err(err) = spawned {
            eprintln!("ferrite: could not start worker thread: {err}");
        }
        JobHandle::new(job, token)
    }

    /// Next pending event, without blocking.
    pub fn try_recv(&self) -> Option<Event> {
        self.rx.try_recv().ok()
    }

    /// Next event, waiting up to `timeout`. For tests and tools, never the UI.
    pub fn recv_timeout(&self, timeout: Duration) -> Option<Event> {
        self.rx.recv_timeout(timeout).ok()
    }
}

struct JobContext {
    job: JobId,
    token: CancelToken,
    tx: Sender<Event>,
    waker: Waker,
}

impl JobContext {
    fn run(self, command: Command) {
        match command {
            Command::ListDir(dir) => {
                listing::list_dir(&dir, &self.token, |msg| {
                    self.send(Event::Listing { job: self.job, msg });
                });
            }
            Command::PreviewText(path) => {
                if let Some(preview) = text::load_text(&path, &self.token, Default::default()) {
                    self.send(Event::Preview {
                        job: self.job,
                        preview,
                    });
                }
            }
        }
    }

    fn send(&self, event: Event) {
        if !self.token.is_cancelled() && self.tx.send(event).is_ok() {
            (self.waker)();
        }
    }
}
