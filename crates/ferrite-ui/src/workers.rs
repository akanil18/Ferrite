//! Bridge between the UI thread and background jobs.
//!
//! The UI sends a [`Command`] and gets a [`JobHandle`] back; the job runs on
//! a bounded lane of threads (file operations get their own thread) and
//! reports through [`Event`]s, waking the UI as it goes. Dropping the handle
//! cancels the job; one still waiting in its lane never runs.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender};
use ferrite_core::copy::Control;
use ferrite_core::jobs::{CancelToken, JobHandle};
use ferrite_core::journal::{self, Interrupted};
use ferrite_core::listing::{self, ListOptions, ListingMsg};
use ferrite_core::ops::{self, OnClash, Op, SystemTrash, TrashBackend};
use ferrite_index::git::RepoStatus;
use ferrite_plugins::Previewer;
use ferrite_preview::Preview;

pub type JobId = u64;

use ferrite_core::lanes::Lane;
use std::sync::LazyLock;

/// Listings (also path completion): a few at once, newest first.
static LISTING: LazyLock<Lane> = LazyLock::new(|| Lane::new("list", 4, 16, Duration::from_secs(2)));
static PREVIEWS: LazyLock<Lane> =
    LazyLock::new(|| Lane::new("preview", 2, 8, Duration::from_secs(3)));
static GIT: LazyLock<Lane> = LazyLock::new(|| Lane::new("git", 1, 4, Duration::from_secs(5)));

/// The lane a command runs in; `None` for its own thread.
fn lane_of(command: &Command) -> Option<&'static Lane> {
    match command {
        Command::ListDir { .. } => Some(&LISTING),
        Command::Preview(_) => Some(&PREVIEWS),
        Command::GitStatus(_) => Some(&GIT),
        _ => None,
    }
}

/// Why `path` can't be read now: its server did not answer a quick probe.
fn unreachable(path: &std::path::Path) -> Option<String> {
    let server = ferrite_core::netprobe::server_of(path)?;
    (!ferrite_core::netprobe::reachable(&server))
        .then(|| format!("The server {server} did not answer. Press F5 to try again in a moment."))
}

/// Work the UI asks for.
#[derive(Debug)]
pub enum Command {
    /// List a folder, sorted on the worker.
    ListDir {
        dir: PathBuf,
        options: ListOptions,
        /// Listed even if the options would leave it out.
        keep: Option<String>,
    },
    /// Load the preview for a file (text, code, image, archive, ...).
    Preview(PathBuf),
    /// Run file operations as one transaction.
    RunOps { ops: Vec<Op>, control: Control },
    /// Look for jobs a crash cut off (`Event::Interrupted`).
    FindInterrupted,
    /// Finish such a job, or undo what it did.
    Recover {
        job: Interrupted,
        resume: bool,
        control: Control,
    },
    /// Save app state (frecency, workspaces): an atomic write, errors logged.
    WriteFile { path: PathBuf, bytes: Vec<u8> },
    /// Git status of the repository containing a folder.
    GitStatus(PathBuf),
    /// Plan and run a copy or move into `dest`. With `choices` `None`, names
    /// that clash with existing entries are sent back as `Event::Clashes`
    /// instead; otherwise each clash gets its choice (Keep both if absent).
    Transfer {
        sources: Vec<PathBuf>,
        dest: PathBuf,
        copy: bool,
        choices: Option<Vec<(String, OnClash)>>,
        control: Control,
    },
    /// Lay out the nested disk map of a size tree for a space this big.
    LayOutMap {
        tree: Arc<ferrite_core::size_tree::Node>,
        width: f32,
        height: f32,
    },
    /// Panics inside the job, as a preview would (tests of panic handling).
    #[cfg(test)]
    CrashPreview,
}

/// What to report when a job panics: the event its caller is waiting for.
enum Failure {
    Listing,
    Preview,
    Git,
    Ops(Vec<Op>),
    Nothing,
}

impl Failure {
    fn of(command: &Command) -> Self {
        match command {
            Command::ListDir { .. } => Self::Listing,
            Command::Preview(_) => Self::Preview,
            Command::GitStatus(_) => Self::Git,
            Command::RunOps { ops, .. } => Self::Ops(ops.clone()),
            Command::Transfer { .. } | Command::Recover { .. } => Self::Ops(Vec::new()),
            Command::WriteFile { .. } | Command::FindInterrupted | Command::LayOutMap { .. } => {
                Self::Nothing
            }
            #[cfg(test)]
            Command::CrashPreview => Self::Preview,
        }
    }

    fn event(self, job: JobId, message: &str) -> Option<Event> {
        let text = format!("Something went wrong inside Ferrite ({message}). See ferrite.log.");
        Some(match self {
            Self::Listing => Event::Listing {
                job,
                msg: ListingMsg::Failed(text),
            },
            Self::Preview => Event::Preview {
                job,
                preview: Preview::Failed(text),
            },
            Self::Git => Event::Git { job, status: None },
            Self::Ops(ops) => Event::OpsDone {
                job,
                ops,
                result: Err(text),
            },
            Self::Nothing => return None,
        })
    }
}

fn ops_message(error: ops::OpError) -> String {
    if error.error.kind() == std::io::ErrorKind::Interrupted && error.rollback_error.is_none() {
        return "Cancelled".to_owned();
    }
    error.to_string()
}

/// Results coming back to the UI.
#[derive(Debug)]
pub enum Event {
    Listing {
        job: JobId,
        msg: ListingMsg,
    },
    Preview {
        job: JobId,
        preview: Preview,
    },
    /// Git status; `None` outside a repository or when git failed.
    Git {
        job: JobId,
        status: Option<Arc<RepoStatus>>,
    },
    /// A `RunOps` or `Transfer` batch finished: `ops` are the ops that were
    /// attempted (`Err` carries a readable message; nothing was changed).
    OpsDone {
        job: JobId,
        ops: Vec<Op>,
        result: Result<(), String>,
    },
    /// A `Transfer` stopped before changing anything: these names already
    /// exist in the destination.
    Clashes {
        job: JobId,
        names: Vec<String>,
    },
    /// The blocks of a `LayOutMap`, relative to its top left corner.
    MapLaidOut {
        job: JobId,
        cells: Vec<ferrite_core::treemap::Cell>,
    },
    /// Copies and moves an earlier run did not finish.
    Interrupted(Vec<Interrupted>),
}

type Waker = Arc<dyn Fn() + Send + Sync>;

pub struct Workers {
    tx: Sender<Event>,
    rx: Receiver<Event>,
    waker: Waker,
    next_id: JobId,
    trash: Arc<dyn TrashBackend>,
    /// Lua previewers, asked before the built-in ones.
    plugins: Option<Previewer>,
    /// What listings from [`Workers::list`] include, and their order.
    pub options: ListOptions,
    /// Compare copied files with their originals.
    pub verify_copies: bool,
    /// Where file operations keep their crash journals.
    pub journal_dir: Option<PathBuf>,
}

/// Saves go through one thread, in the order they were asked for, so an
/// older save of a file never lands after a newer one (and two writes never
/// share the temporary file).
fn save_in_order(path: PathBuf, bytes: Vec<u8>) {
    type Save = (PathBuf, Vec<u8>);
    static SAVER: std::sync::OnceLock<Option<Sender<Save>>> = std::sync::OnceLock::new();
    let saver = SAVER.get_or_init(|| {
        let (tx, rx) = crossbeam_channel::unbounded::<Save>();
        std::thread::Builder::new()
            .name("ferrite-saver".into())
            .spawn(move || {
                for (path, bytes) in rx {
                    if let Err(err) = ferrite_core::config::write_atomic(&path, &bytes) {
                        log::warn!("could not save {}: {err}", path.display());
                    }
                }
            })
            .map_err(|err| log::warn!("could not start the saver thread: {err}"))
            .ok()
            .map(|_| tx)
    });
    match saver {
        Some(tx) => drop(tx.send((path, bytes))),
        None => {
            if let Err(err) = ferrite_core::config::write_atomic(&path, &bytes) {
                log::warn!("could not save {}: {err}", path.display());
            }
        }
    }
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
            trash: Arc::new(SystemTrash),
            plugins: None,
            options: ListOptions::default(),
            verify_copies: false,
            journal_dir: None,
        }
    }

    /// Lets plugins preview the file types they registered.
    pub fn set_plugins(&mut self, previewer: Previewer) {
        self.plugins = Some(previewer);
    }

    /// Uses `trash` for deletes instead of the system trash (tests).
    pub fn with_trash(mut self, trash: impl TrashBackend + 'static) -> Self {
        self.trash = Arc::new(trash);
        self
    }

    /// New workers with their own event channel, sharing the waker and trash
    /// (one per pane, plus one for app-level jobs).
    pub fn sibling(&self) -> Self {
        let (tx, rx) = crossbeam_channel::unbounded();
        Self {
            tx,
            rx,
            waker: Arc::clone(&self.waker),
            next_id: 0,
            trash: Arc::clone(&self.trash),
            plugins: self.plugins.clone(),
            options: self.options,
            verify_copies: self.verify_copies,
            journal_dir: self.journal_dir.clone(),
        }
    }

    /// Lists `dir` with these workers' options, always including `keep`.
    pub fn list(&mut self, dir: PathBuf, keep: Option<String>) -> JobHandle {
        let options = self.options;
        self.submit(Command::ListDir { dir, options, keep })
    }

    /// The function that wakes the UI (shared with other background work).
    pub fn waker(&self) -> Arc<dyn Fn() + Send + Sync> {
        Arc::clone(&self.waker)
    }

    /// Starts a job. Keep the handle for as long as the result is wanted.
    pub fn submit(&mut self, command: Command) -> JobHandle {
        self.next_id += 1;
        let job = self.next_id;
        let token = CancelToken::new();
        if let Command::WriteFile { path, bytes } = command {
            save_in_order(path, bytes);
            return JobHandle::new(job, token);
        }
        let ctx = JobContext {
            job,
            token: token.clone(),
            tx: self.tx.clone(),
            waker: Arc::clone(&self.waker),
            trash: Arc::clone(&self.trash),
            plugins: self.plugins.clone(),
            verify_copies: self.verify_copies,
            journal_dir: self.journal_dir.clone(),
        };
        if let Some(lane) = lane_of(&command) {
            lane.submit(token.clone(), move || ctx.run(command));
            return JobHandle::new(job, token);
        }
        let spawned = std::thread::Builder::new()
            .name(format!("ferrite-job-{job}"))
            .spawn(move || ctx.run(command));
        if let Err(err) = spawned {
            log::warn!("could not start worker thread: {err}");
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
    trash: Arc<dyn TrashBackend>,
    plugins: Option<Previewer>,
    verify_copies: bool,
    journal_dir: Option<PathBuf>,
}

impl JobContext {
    /// Runs `command`; a panic inside it becomes the job's normal failure
    /// event, so the UI never waits forever for a job that died.
    fn run(self, command: Command) {
        let failure = Failure::of(&command);
        let outcome =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.run_command(command)));
        if let Err(payload) = outcome {
            let message = ferrite_core::logging::panic_message(&*payload);
            log::error!("background job {} failed: {message}", self.job);
            if let Some(event) = failure.event(self.job, &message) {
                let _ = self.tx.send(event);
                (self.waker)();
            }
        }
    }

    fn run_command(&self, command: Command) {
        match command {
            Command::ListDir { dir, .. } if let Some(why) = unreachable(&dir) => {
                self.send(Event::Listing {
                    job: self.job,
                    msg: ListingMsg::Failed(why),
                });
            }
            Command::Preview(path) if let Some(why) = unreachable(&path) => {
                self.send(Event::Preview {
                    job: self.job,
                    preview: Preview::Failed(why),
                });
            }
            Command::GitStatus(dir)
                if ferrite_core::remote::is_remote(&dir) || unreachable(&dir).is_some() =>
            {
                self.send(Event::Git {
                    job: self.job,
                    status: None,
                });
            }
            Command::ListDir { dir, options, keep } => {
                listing::list_dir_opts(&dir, options, keep.as_deref(), &self.token, |msg| {
                    self.send(Event::Listing { job: self.job, msg });
                });
            }
            Command::LayOutMap {
                tree,
                width,
                height,
            } => {
                let cells = ferrite_core::treemap::nested(&tree, [0.0, 0.0, width, height]);
                self.send(Event::MapLaidOut {
                    job: self.job,
                    cells,
                });
            }
            Command::RunOps { ops, control } => self.run_ops(ops, &control),
            Command::FindInterrupted => {
                let dir = self.journal_dir.as_deref();
                let found = dir.map(journal::find_interrupted).unwrap_or_default();
                if !found.is_empty() {
                    let _ = self.tx.send(Event::Interrupted(found));
                    (self.waker)();
                }
            }
            Command::Recover {
                job,
                resume,
                control,
            } => self.recover(job, resume, &control),
            #[cfg(test)]
            Command::CrashPreview => panic!("a preview decoder bug"),
            Command::WriteFile { path, bytes } => save_in_order(path, bytes),
            Command::Transfer {
                sources,
                dest,
                copy,
                choices,
                control,
            } => {
                let Some(choices) = choices else {
                    let names = ops::transfer_clashes(&sources, &dest, copy);
                    if names.is_empty() {
                        self.run_ops(ops::plan_transfer(&sources, &dest, copy), &control);
                    } else {
                        let _ = self.tx.send(Event::Clashes {
                            job: self.job,
                            names,
                        });
                        (self.waker)();
                    }
                    return;
                };
                let choose = |name: &str| {
                    choices
                        .iter()
                        .find(|(n, _)| n == name)
                        .map_or(OnClash::KeepBoth, |(_, c)| *c)
                };
                let batch = ops::plan_transfer_with(&sources, &dest, copy, choose);
                self.run_ops(batch, &control);
            }
            Command::GitStatus(dir) => {
                let status =
                    ferrite_index::git::status(&dir, self.token.flag()).unwrap_or_else(|err| {
                        log::warn!("git status failed in {}: {err}", dir.display());
                        None
                    });
                self.send(Event::Git {
                    job: self.job,
                    status: status.map(Arc::new),
                });
            }
            Command::Preview(path) => {
                if let Some(preview) = self.plugin_preview(&path) {
                    self.send(Event::Preview {
                        job: self.job,
                        preview,
                    });
                } else if let Some(preview) = ferrite_preview::load(&path, &self.token) {
                    self.send(Event::Preview {
                        job: self.job,
                        preview,
                    });
                }
            }
        }
    }

    /// A plugin's preview for `path`, if a plugin handles its type.
    fn plugin_preview(&self, path: &std::path::Path) -> Option<Preview> {
        // Plugins read files themselves, which only works on this computer.
        if ferrite_core::remote::is_remote(path) {
            return None;
        }
        let plugins = self.plugins.as_ref().filter(|p| p.handles(path))?;
        Some(match plugins.preview(path)? {
            Ok(p) => Preview::Code {
                language: p.name,
                lines: p
                    .lines
                    .into_iter()
                    .map(|text| {
                        vec![ferrite_preview::Span {
                            text,
                            tok: ferrite_preview::Tok::Plain,
                        }]
                    })
                    .collect(),
                truncated: false,
            },
            Err(err) => Preview::Failed(format!("Plugin preview failed: {err}")),
        })
    }

    /// Dropping the handle does not stop this (a half-done batch is worse);
    /// `control` does, rolling back. Always reports back.
    fn run_ops(&self, batch: Vec<Op>, control: &Control) {
        let result = self.runner(control).run(&batch).map_err(ops_message);
        self.ops_done(batch, result);
    }

    fn recover(&self, job: Interrupted, resume: bool, control: &Control) {
        let runner = self.runner(control);
        let ops = job.ops.clone();
        if resume {
            let result = runner.resume(job).map_err(|e| {
                let why = ops_message(e);
                format!("{why}. It can be resumed the next time Ferrite starts")
            });
            self.ops_done(ops, result);
        } else {
            // Nothing is left of the batch, so there is nothing to record.
            let result = runner.roll_back(job).map_err(|e| e.to_string());
            self.ops_done(Vec::new(), result);
        }
    }

    fn runner<'a>(&'a self, control: &'a Control) -> ops::Runner<'a> {
        let mut runner = ops::Runner::new(self.trash.as_ref(), control);
        runner.verify = self.verify_copies;
        runner.journal_dir = self.journal_dir.as_deref();
        runner
    }

    fn ops_done(&self, ops: Vec<Op>, result: Result<(), String>) {
        let _ = self.tx.send(Event::OpsDone {
            job: self.job,
            ops,
            result,
        });
        (self.waker)();
    }

    fn send(&self, event: Event) {
        if !self.token.is_cancelled() && self.tx.send(event).is_ok() {
            (self.waker)();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panicking_job_reports_failure_and_workers_keep_going() {
        let mut workers = Workers::new(|| {});
        let crashed = workers.submit(Command::CrashPreview);
        let event = workers
            .recv_timeout(Duration::from_secs(10))
            .expect("an event");
        match event {
            Event::Preview {
                job,
                preview: Preview::Failed(text),
            } => {
                assert_eq!(job, crashed.id());
                assert!(text.contains("a preview decoder bug"), "{text}");
            }
            other => panic!("expected a failed preview, got {other:?}"),
        }
        // The next job runs normally.
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a.txt"), "x").unwrap();
        let _list = workers.list(tmp.path().to_path_buf(), None);
        let mut done = false;
        while let Some(event) = workers.recv_timeout(Duration::from_secs(10)) {
            if let Event::Listing {
                msg: ListingMsg::Done(entries),
                ..
            } = event
            {
                assert_eq!(entries.len(), 1);
                done = true;
                break;
            }
        }
        assert!(done);
    }
}
