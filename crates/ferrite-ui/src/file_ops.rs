//! Runs file operations one batch at a time on a worker and keeps the undo
//! history. Requests made while a batch runs wait in a queue, so undo always
//! sees the batches before it.

use std::collections::VecDeque;
use std::path::PathBuf;

use ferrite_core::jobs::JobHandle;
use ferrite_core::ops::{self, OnClash, Op};
use ferrite_core::undo::{Batch, UndoLog};

use crate::workers::{Command, Event, Workers};

/// Something the user asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Run `ops`; `label` overrides the generated description and `select`
    /// names the entry to select in the current folder afterwards.
    Run {
        ops: Vec<Op>,
        label: Option<String>,
        select: Option<String>,
    },
    /// Copy or move `sources` into `dest` (names planned on the worker).
    Transfer {
        sources: Vec<PathBuf>,
        dest: PathBuf,
        copy: bool,
    },
    Undo,
    Redo,
}

/// A copy or move into a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transfer {
    pub sources: Vec<PathBuf>,
    pub dest: PathBuf,
    pub copy: bool,
}

/// A transfer waiting for the user to say what to do with names that
/// already exist in the destination.
#[derive(Debug)]
pub struct Conflict {
    pub transfer: Transfer,
    /// Clashing names, in order.
    pub names: Vec<String>,
    /// Choices made so far, one per name from the start.
    pub choices: Vec<(String, OnClash)>,
}

impl Conflict {
    /// The name being asked about.
    pub fn current(&self) -> Option<&str> {
        self.names.get(self.choices.len()).map(String::as_str)
    }

    /// Names still to decide, the current one included.
    pub fn left(&self) -> usize {
        self.names.len() - self.choices.len()
    }
}

enum Kind {
    New {
        label: Option<String>,
        select: Option<String>,
    },
    Transfer(Transfer),
    Undo(Batch),
    Redo(Batch),
}

struct Running {
    job: JobHandle,
    kind: Kind,
}

/// What a finished batch means for the UI.
#[derive(Debug, PartialEq, Eq)]
pub struct Finished {
    /// Toast text: `Ok` for info, `Err` for an error.
    pub message: Result<String, String>,
    /// Entry to select after refreshing.
    pub select: Option<String>,
    /// The operations that ran (for an undo, the inverse ones), so state
    /// keyed by path (tags) can follow moves.
    pub done: Vec<Op>,
    /// The batch that failed (and was rolled back), so it can be retried
    /// as administrator.
    pub failed: Vec<Op>,
}

#[derive(Default)]
pub struct FileOps {
    pub log: UndoLog,
    queue: VecDeque<Request>,
    running: Option<Running>,
    conflict: Option<Conflict>,
    /// Transfers whose clashes were decided, run before the queue.
    resolved: Option<(Transfer, Vec<(String, OnClash)>)>,
    /// `(done, total)` of the running batch, once it reports.
    progress: Option<(usize, usize)>,
}

impl FileOps {
    pub fn request(&mut self, request: Request) {
        self.queue.push_back(request);
    }

    pub fn is_busy(&self) -> bool {
        self.running.is_some() || self.conflict.is_some() || !self.queue.is_empty()
    }

    /// The transfer asking what to do about clashing names, if any.
    pub fn conflict(&self) -> Option<&Conflict> {
        self.conflict.as_ref()
    }

    /// `(done, total)` ops of the batch running now, for a status line.
    pub fn progress(&self) -> Option<(usize, usize)> {
        self.running.as_ref().and(self.progress)
    }

    /// Answers the current clash; `all` applies the choice to the rest.
    /// Once every name has an answer the transfer runs next.
    pub fn resolve(&mut self, choice: OnClash, all: bool) {
        let Some(conflict) = &mut self.conflict else {
            return;
        };
        while let Some(name) = conflict.current().map(str::to_owned) {
            conflict.choices.push((name, choice));
            if !all {
                break;
            }
        }
        if conflict.current().is_none()
            && let Some(done) = self.conflict.take()
        {
            self.resolved = Some((done.transfer, done.choices));
        }
    }

    /// Drops the waiting transfer: nothing is copied or moved.
    pub fn cancel_conflict(&mut self) {
        self.conflict = None;
    }

    /// Starts the next queued request if nothing is running. Returns a
    /// message for requests that had nothing to do ("Nothing to undo").
    pub fn pump(&mut self, workers: &mut Workers) -> Option<Finished> {
        while self.running.is_none() && self.conflict.is_none() {
            if let Some((transfer, choices)) = self.resolved.take() {
                let command = Command::Transfer {
                    sources: transfer.sources.clone(),
                    dest: transfer.dest.clone(),
                    copy: transfer.copy,
                    choices: Some(choices),
                };
                self.start(workers, command, Kind::Transfer(transfer));
                continue;
            }
            let request = self.queue.pop_front()?;
            let (command, kind) = match request {
                Request::Run { ops, .. } if ops.is_empty() => continue,
                Request::Run { ops, label, select } => {
                    (Command::RunOps(ops), Kind::New { label, select })
                }
                Request::Transfer {
                    sources,
                    dest,
                    copy,
                } => (
                    Command::Transfer {
                        sources: sources.clone(),
                        dest: dest.clone(),
                        copy,
                        choices: None,
                    },
                    Kind::Transfer(Transfer {
                        sources,
                        dest,
                        copy,
                    }),
                ),
                Request::Undo => match self.log.start_undo() {
                    Some((batch, undo)) => (Command::RunOps(undo), Kind::Undo(batch)),
                    None => return Some(info("Nothing to undo")),
                },
                Request::Redo => match self.log.start_redo() {
                    Some((batch, redo)) => (Command::RunOps(redo), Kind::Redo(batch)),
                    None => return Some(info("Nothing to redo")),
                },
            };
            self.start(workers, command, kind);
        }
        None
    }

    fn start(&mut self, workers: &mut Workers, command: Command, kind: Kind) {
        self.progress = None;
        self.running = Some(Running {
            job: workers.submit(command),
            kind,
        });
    }

    /// Handles `OpsDone`, `OpsProgress` and `Clashes` events for the running
    /// batch (`Ok(None)` when there is nothing to show yet); other events
    /// come back untouched.
    pub fn handle(&mut self, event: Event) -> Result<Option<Finished>, Event> {
        let ours = |job| self.running.as_ref().map(|r| r.job.id()) == Some(job);
        let (job, ops, result) = match event {
            Event::OpsDone { job, ops, result } => (job, ops, result),
            Event::OpsProgress { job, done, total } if ours(job) => {
                self.progress = Some((done, total));
                return Ok(None);
            }
            Event::Clashes { job, names } if ours(job) => {
                if let Some(Running {
                    kind: Kind::Transfer(transfer),
                    ..
                }) = self.running.take()
                {
                    self.conflict = Some(Conflict {
                        transfer,
                        names,
                        choices: Vec::new(),
                    });
                }
                return Ok(None);
            }
            event => return Err(event),
        };
        if self.running.as_ref().map(|r| r.job.id()) != Some(job) {
            return Err(Event::OpsDone { job, ops, result });
        }
        let Some(running) = self.running.take() else {
            return Err(Event::OpsDone { job, ops, result });
        };
        let ok = result.is_ok();
        let finished = match running.kind {
            Kind::New { label, select } => self.finish_new(label, select, ops, result),
            Kind::Transfer(_) => self.finish_new(None, None, ops, result),
            Kind::Undo(batch) => {
                self.log.finish(ok);
                match result {
                    Ok(()) => Finished {
                        select: landing_name(&batch.undo_ops()),
                        message: Ok(undo_message(&batch)),
                        done: batch.undo_ops(),
                        failed: Vec::new(),
                    },
                    Err(e) => error(format!("Undo failed: {e}")),
                }
            }
            Kind::Redo(batch) => {
                self.log.finish(ok);
                match result {
                    Ok(()) => Finished {
                        select: landing_name(&batch.ops),
                        message: Ok(redo_message(&batch)),
                        done: batch.ops.clone(),
                        failed: Vec::new(),
                    },
                    Err(e) => error(format!("Redo failed: {e}")),
                }
            }
        };
        Ok(Some(finished))
    }
}

impl FileOps {
    /// Records a new batch that ran, and describes it.
    fn finish_new(
        &mut self,
        label: Option<String>,
        select: Option<String>,
        ops: Vec<Op>,
        result: Result<(), String>,
    ) -> Finished {
        let label = label.unwrap_or_else(|| ops::describe_batch(&ops));
        let select = select.or_else(|| landing_name(&ops));
        match result {
            Ok(()) if ops.is_empty() => info("Nothing to do"),
            Ok(()) => {
                self.log.record(Batch {
                    label: label.clone(),
                    ops: ops.clone(),
                });
                Finished {
                    message: Ok(label),
                    select,
                    done: ops,
                    failed: Vec::new(),
                }
            }
            Err(e) => Finished {
                failed: ops,
                ..error(e)
            },
        }
    }
}

fn info(text: &str) -> Finished {
    Finished {
        message: Ok(text.to_owned()),
        select: None,
        done: Vec::new(),
        failed: Vec::new(),
    }
}

fn error(text: String) -> Finished {
    Finished {
        message: Err(text),
        select: None,
        done: Vec::new(),
        failed: Vec::new(),
    }
}

fn undo_message(batch: &Batch) -> String {
    match batch.ops.len() {
        1 => ops::describe_undo(&batch.ops),
        _ => format!("Undone: {}", batch.label),
    }
}

fn redo_message(batch: &Batch) -> String {
    match batch.ops.len() {
        1 => ops::describe_redo(&batch.ops),
        _ => format!("Redone: {}", batch.label),
    }
}

/// Name of the entry the first op created or moved to, to select it.
fn landing_name(ops: &[Op]) -> Option<String> {
    let path = ops
        .iter()
        .filter(|op| !ops::is_bookkeeping(op))
        .find_map(|op| match op {
            Op::Copy { to, .. } | Op::Move { to, .. } => Some(to),
            Op::CreateDir { path } | Op::Restore { path } => Some(path),
            Op::Zip { dest, .. }
            | Op::Extract { dest, .. }
            | Op::CreateFile { path: dest, .. }
            | Op::Link { path: dest, .. }
            | Op::SetAttributes { path: dest, .. } => Some(dest),
            Op::Trash { .. } | Op::RemoveDir { .. } => None,
        })?;
    // Temp names from two-phase renames are not worth selecting.
    let name = path.file_name()?.to_string_lossy().into_owned();
    (!name.starts_with(".ferrite-rename-")).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrite_core::ops::FolderTrash;
    use std::fs;
    use std::time::Duration;

    fn run(ops: &mut FileOps, workers: &mut Workers) -> Finished {
        if let Some(done) = ops.pump(workers) {
            return done;
        }
        let event = workers
            .recv_timeout(Duration::from_secs(10))
            .expect("no event");
        ops.handle(event).expect("not ours").expect("no result")
    }

    #[test]
    fn trash_then_undo_then_redo() {
        let tmp = tempfile::tempdir().unwrap();
        let trash = FolderTrash {
            dir: tmp.path().join(".trash"),
        };
        let mut workers = Workers::new(|| {}).with_trash(trash);
        let file = tmp.path().join("voice-lab");
        fs::create_dir(&file).unwrap();
        let mut ops = FileOps::default();

        ops.request(Request::Run {
            ops: vec![Op::Trash { path: file.clone() }],
            label: None,
            select: None,
        });
        let done = run(&mut ops, &mut workers);
        assert_eq!(done.message.unwrap(), "Moved voice-lab to the trash");
        assert!(!file.exists());

        ops.request(Request::Undo);
        let done = run(&mut ops, &mut workers);
        let dir = tmp
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            done.message.unwrap(),
            format!("Undone: voice-lab is back in {dir}")
        );
        assert_eq!(done.select.as_deref(), Some("voice-lab"));
        assert!(file.exists());

        ops.request(Request::Redo);
        assert!(
            run(&mut ops, &mut workers)
                .message
                .unwrap()
                .starts_with("Redone")
        );
        assert!(!file.exists());
        assert!(!ops.is_busy());
    }

    #[test]
    fn transfer_records_planned_ops_and_failures_are_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let mut workers = Workers::new(|| {});
        fs::write(tmp.path().join("a.txt"), "a").unwrap();
        let mut ops = FileOps::default();
        ops.request(Request::Transfer {
            sources: vec![tmp.path().join("a.txt")],
            dest: tmp.path().to_path_buf(),
            copy: true,
        });
        let done = run(&mut ops, &mut workers);
        assert_eq!(done.select.as_deref(), Some("a (copy).txt"));
        assert_eq!(ops.log.undo_len(), 1);

        ops.request(Request::Run {
            ops: vec![Op::Move {
                from: tmp.path().join("missing"),
                to: tmp.path().join("b"),
            }],
            label: None,
            select: None,
        });
        assert!(run(&mut ops, &mut workers).message.is_err());
        assert_eq!(ops.log.undo_len(), 1);
    }

    #[test]
    fn clashes_wait_for_a_choice_then_overwrite_skip_or_keep_both() {
        let tmp = tempfile::tempdir().unwrap();
        let trash = FolderTrash {
            dir: tmp.path().join(".trash"),
        };
        let mut workers = Workers::new(|| {}).with_trash(trash);
        let (src, dest) = (tmp.path().join("src"), tmp.path().join("dest"));
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dest).unwrap();
        for name in ["a.txt", "b.txt", "c.txt"] {
            fs::write(src.join(name), "new").unwrap();
        }
        fs::write(dest.join("a.txt"), "old").unwrap();
        fs::write(dest.join("b.txt"), "old").unwrap();
        let mut ops = FileOps::default();
        let transfer = |ops: &mut FileOps| {
            ops.request(Request::Transfer {
                sources: ["a.txt", "b.txt", "c.txt"].map(|n| src.join(n)).to_vec(),
                dest: dest.clone(),
                copy: true,
            })
        };
        transfer(&mut ops);
        assert!(ops.pump(&mut workers).is_none());
        let event = workers.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(ops.handle(event).unwrap().is_none());
        let conflict = ops.conflict().expect("asks");
        assert_eq!(conflict.current(), Some("a.txt"));
        assert_eq!(conflict.left(), 2);
        assert!(!dest.join("c.txt").exists(), "nothing ran yet");

        ops.resolve(OnClash::Overwrite, false);
        assert_eq!(ops.conflict().unwrap().current(), Some("b.txt"));
        ops.resolve(OnClash::Skip, false);
        assert!(ops.conflict().is_none());
        let done = run(&mut ops, &mut workers);
        assert_eq!(done.message.unwrap(), "Copied 2 items to dest");
        assert_eq!(fs::read_to_string(dest.join("a.txt")).unwrap(), "new");
        assert_eq!(fs::read_to_string(dest.join("b.txt")).unwrap(), "old");
        assert!(dest.join("c.txt").exists());

        ops.request(Request::Undo);
        run(&mut ops, &mut workers);
        assert_eq!(fs::read_to_string(dest.join("a.txt")).unwrap(), "old");
        assert!(!dest.join("c.txt").exists());

        // Keep both for all; cancelling drops a transfer.
        transfer(&mut ops);
        ops.pump(&mut workers);
        let event = workers.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(ops.handle(event).unwrap().is_none());
        ops.resolve(OnClash::KeepBoth, true);
        run(&mut ops, &mut workers);
        assert!(dest.join("a (copy).txt").exists() && dest.join("b (copy).txt").exists());
        transfer(&mut ops);
        ops.pump(&mut workers);
        let event = workers.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(ops.handle(event).unwrap().is_none());
        ops.cancel_conflict();
        assert!(!ops.is_busy());
    }

    #[test]
    fn nothing_to_undo() {
        let mut workers = Workers::new(|| {});
        let mut ops = FileOps::default();
        ops.request(Request::Undo);
        assert_eq!(
            run(&mut ops, &mut workers).message.unwrap(),
            "Nothing to undo"
        );
    }
}
