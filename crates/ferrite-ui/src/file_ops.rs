//! Runs file operations one batch at a time on a worker and keeps the undo
//! history. Requests made while a batch runs wait in a queue, so undo always
//! sees the batches before it.

use std::collections::VecDeque;
use std::path::PathBuf;

use ferrite_core::jobs::JobHandle;
use ferrite_core::ops::{self, Op};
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

enum Kind {
    New {
        label: Option<String>,
        select: Option<String>,
    },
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
}

#[derive(Default)]
pub struct FileOps {
    pub log: UndoLog,
    queue: VecDeque<Request>,
    running: Option<Running>,
}

impl FileOps {
    pub fn request(&mut self, request: Request) {
        self.queue.push_back(request);
    }

    pub fn is_busy(&self) -> bool {
        self.running.is_some() || !self.queue.is_empty()
    }

    /// Starts the next queued request if nothing is running. Returns a
    /// message for requests that had nothing to do ("Nothing to undo").
    pub fn pump(&mut self, workers: &mut Workers) -> Option<Finished> {
        while self.running.is_none() {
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
                        sources,
                        dest,
                        copy,
                    },
                    Kind::New {
                        label: None,
                        select: None,
                    },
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
            self.running = Some(Running {
                job: workers.submit(command),
                kind,
            });
        }
        None
    }

    /// Handles an `OpsDone` event for the running batch; other events come
    /// back untouched.
    pub fn handle(&mut self, event: Event) -> Result<Finished, Event> {
        let Event::OpsDone { job, ops, result } = event else {
            return Err(event);
        };
        if self.running.as_ref().map(|r| r.job.id()) != Some(job) {
            return Err(Event::OpsDone { job, ops, result });
        }
        let Some(running) = self.running.take() else {
            return Err(Event::OpsDone { job, ops, result });
        };
        let ok = result.is_ok();
        let finished = match running.kind {
            Kind::New { label, select } => {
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
                        }
                    }
                    Err(e) => error(e),
                }
            }
            Kind::Undo(batch) => {
                self.log.finish(ok);
                match result {
                    Ok(()) => Finished {
                        select: landing_name(&batch.undo_ops()),
                        message: Ok(undo_message(&batch)),
                        done: batch.undo_ops(),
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
                    },
                    Err(e) => error(format!("Redo failed: {e}")),
                }
            }
        };
        Ok(finished)
    }
}

fn info(text: &str) -> Finished {
    Finished {
        message: Ok(text.to_owned()),
        select: None,
        done: Vec::new(),
    }
}

fn error(text: String) -> Finished {
    Finished {
        message: Err(text),
        select: None,
        done: Vec::new(),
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
    let path = ops.iter().find_map(|op| match op {
        Op::Copy { to, .. } | Op::Move { to, .. } => Some(to),
        Op::CreateDir { path } | Op::Restore { path } => Some(path),
        Op::Zip { dest, .. } | Op::CreateFile { path: dest, .. } | Op::Link { path: dest, .. } => {
            Some(dest)
        }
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
        ops.handle(event).expect("not ours")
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
