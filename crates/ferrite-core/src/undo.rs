//! Undo/redo history of operation batches.
//!
//! Batches run on a worker, so undo/redo is two-step: `start_undo` takes the
//! newest batch and returns the inverse ops to run; when they finish,
//! `finish(true)` moves it to the redo stack (or `finish(false)` puts it back).

use crate::ops::Op;

/// One user action (possibly many ops), e.g. "Moved 3 items to archive".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Batch {
    pub label: String,
    /// The ops as executed, in order.
    pub ops: Vec<Op>,
}

impl Batch {
    /// Ops that undo this batch: inverses in reverse order.
    pub fn undo_ops(&self) -> Vec<Op> {
        self.ops.iter().rev().map(Op::inverse).collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Undo,
    Redo,
}

#[derive(Debug)]
pub struct UndoLog {
    done: Vec<Batch>,
    undone: Vec<Batch>,
    in_flight: Option<(Direction, Batch)>,
    limit: usize,
}

impl Default for UndoLog {
    fn default() -> Self {
        Self::new(200)
    }
}

impl UndoLog {
    pub fn new(limit: usize) -> Self {
        Self {
            done: Vec::new(),
            undone: Vec::new(),
            in_flight: None,
            limit: limit.max(1),
        }
    }

    /// Records a batch that just succeeded. Clears the redo stack.
    pub fn record(&mut self, batch: Batch) {
        if batch.ops.is_empty() {
            return;
        }
        self.undone.clear();
        self.done.push(batch);
        if self.done.len() > self.limit {
            self.done.remove(0);
        }
    }

    pub fn can_undo(&self) -> bool {
        self.in_flight.is_none() && !self.done.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        self.in_flight.is_none() && !self.undone.is_empty()
    }

    pub fn is_busy(&self) -> bool {
        self.in_flight.is_some()
    }

    /// Takes the newest batch; returns `(batch, ops to run)`.
    pub fn start_undo(&mut self) -> Option<(Batch, Vec<Op>)> {
        if self.in_flight.is_some() {
            return None;
        }
        let batch = self.done.pop()?;
        let ops = batch.undo_ops();
        self.in_flight = Some((Direction::Undo, batch.clone()));
        Some((batch, ops))
    }

    /// Takes the newest undone batch; returns `(batch, ops to run)`.
    pub fn start_redo(&mut self) -> Option<(Batch, Vec<Op>)> {
        if self.in_flight.is_some() {
            return None;
        }
        let batch = self.undone.pop()?;
        let ops = batch.ops.clone();
        self.in_flight = Some((Direction::Redo, batch.clone()));
        Some((batch, ops))
    }

    /// Reports how the in-flight undo/redo went. On failure the batch goes
    /// back where it was (the executor already rolled the files back).
    pub fn finish(&mut self, success: bool) -> Option<Direction> {
        let (dir, batch) = self.in_flight.take()?;
        match (dir, success) {
            (Direction::Undo, true) | (Direction::Redo, false) => self.undone.push(batch),
            (Direction::Redo, true) | (Direction::Undo, false) => self.done.push(batch),
        }
        Some(dir)
    }

    pub fn undo_len(&self) -> usize {
        self.done.len()
    }

    pub fn redo_len(&self) -> usize {
        self.undone.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn batch(name: &str) -> Batch {
        Batch {
            label: name.into(),
            ops: vec![Op::Move {
                from: PathBuf::from(format!("a/{name}")),
                to: PathBuf::from(format!("b/{name}")),
            }],
        }
    }

    #[test]
    fn undo_then_redo() {
        let mut log = UndoLog::default();
        log.record(batch("x"));
        let (b, ops) = log.start_undo().unwrap();
        assert_eq!(b.label, "x");
        assert_eq!(
            ops,
            [Op::Move {
                from: "b/x".into(),
                to: "a/x".into()
            }]
        );
        assert!(!log.can_undo() && !log.can_redo(), "busy while in flight");
        assert_eq!(log.finish(true), Some(Direction::Undo));
        assert!(log.can_redo());
        let (_, ops) = log.start_redo().unwrap();
        assert_eq!(ops, b.ops);
        log.finish(true);
        assert_eq!((log.undo_len(), log.redo_len()), (1, 0));
    }

    #[test]
    fn undo_ops_are_reversed_inverses() {
        let b = Batch {
            label: "two".into(),
            ops: vec![
                Op::CreateDir { path: "n".into() },
                Op::Move {
                    from: "f".into(),
                    to: "n/f".into(),
                },
            ],
        };
        assert_eq!(
            b.undo_ops(),
            [
                Op::Move {
                    from: "n/f".into(),
                    to: "f".into()
                },
                Op::RemoveDir { path: "n".into() }
            ]
        );
    }

    #[test]
    fn failed_undo_keeps_the_batch_undoable() {
        let mut log = UndoLog::default();
        log.record(batch("x"));
        log.start_undo().unwrap();
        log.finish(false);
        assert_eq!((log.undo_len(), log.redo_len()), (1, 0));
        assert!(log.can_undo());
    }

    #[test]
    fn failed_redo_keeps_the_batch_redoable() {
        let mut log = UndoLog::default();
        log.record(batch("x"));
        log.start_undo().unwrap();
        log.finish(true);
        log.start_redo().unwrap();
        log.finish(false);
        assert_eq!((log.undo_len(), log.redo_len()), (0, 1));
    }

    #[test]
    fn new_work_clears_redo() {
        let mut log = UndoLog::default();
        log.record(batch("x"));
        log.start_undo().unwrap();
        log.finish(true);
        log.record(batch("y"));
        assert!(!log.can_redo());
        assert!(log.start_redo().is_none());
    }

    #[test]
    fn empty_history_and_double_start() {
        let mut log = UndoLog::default();
        assert!(log.start_undo().is_none());
        assert!(log.start_redo().is_none());
        assert_eq!(log.finish(true), None);
        log.record(Batch {
            label: "nothing".into(),
            ops: vec![],
        });
        assert!(!log.can_undo(), "empty batches are not recorded");
        log.record(batch("x"));
        log.record(batch("y"));
        assert!(log.start_undo().is_some());
        assert!(log.start_undo().is_none(), "one at a time");
    }

    #[test]
    fn history_is_capped() {
        let mut log = UndoLog::new(2);
        for n in ["a", "b", "c"] {
            log.record(batch(n));
        }
        assert_eq!(log.undo_len(), 2);
        assert_eq!(log.start_undo().unwrap().0.label, "c");
    }
}
