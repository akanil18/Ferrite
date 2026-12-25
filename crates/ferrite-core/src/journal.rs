//! Crash safety for jobs that copy data.
//!
//! The plan of a job is written and flushed to a small file before anything
//! is touched, and the steps are noted as they happen; the file is removed
//! when the job ends. One that is still there at the next start belongs to
//! a job that was cut off, which can then be resumed or rolled back
//! ([`crate::ops::Runner`]).
//!
//! Every line starts with a checksum, so a line torn by a power cut (and
//! anything after it) is ignored. The file stays locked while its job runs:
//! other Ferrite windows leave it alone.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::ops::{Op, describe_batch};

const HEADER: &str = "ferrite-journal 1";
const EXTENSION: &str = "journal";

/// Ops `start..end`, copied together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Group {
    pub start: usize,
    pub end: usize,
    /// All data is copied; only the originals of a move are left to trash.
    pub copied: bool,
}

/// The open journal of a job.
#[derive(Debug)]
pub struct Journal {
    file: File,
    path: PathBuf,
}

/// A job that was cut off by a crash or power cut.
#[derive(Debug)]
pub struct Interrupted {
    pub(crate) journal: Journal,
    pub ops: Vec<Op>,
    /// How many ops had finished.
    pub(crate) done: usize,
    /// The copy that was running.
    pub(crate) group: Option<Group>,
}

impl Interrupted {
    /// What the job was doing: "Copied 3 items to archive".
    pub fn describe(&self) -> String {
        describe_batch(&self.ops)
    }

    /// Forgets the job, leaving all files as they are.
    pub fn dismiss(self) {
        self.journal.finish();
    }
}

impl Journal {
    /// Writes the plan of `ops` to a new journal in `dir`. `None` when the
    /// job needs none (it copies no data) or can't be written down.
    pub fn create(dir: &Path, ops: &[Op]) -> io::Result<Option<Self>> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        if !ops.iter().any(may_copy) {
            return Ok(None);
        }
        let Some(lines) = ops.iter().map(encode).collect::<Option<Vec<String>>>() else {
            return Ok(None);
        };
        fs::create_dir_all(dir)?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("{now}-{}-{n}", std::process::id());
        // Only complete, locked journals ever have the real extension.
        let tmp = dir.join(format!("{name}.tmp"));
        let path = dir.join(format!("{name}.{EXTENSION}"));
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        let mut text = seal(HEADER);
        for line in &lines {
            text.push_str(&seal(line));
        }
        text.push_str(&seal("begin"));
        let written = file
            .try_lock()
            .map_err(io::Error::from)
            .and_then(|()| file.write_all(text.as_bytes()))
            .and_then(|()| file.sync_all())
            .and_then(|()| fs::rename(&tmp, &path));
        if let Err(err) = written {
            let _ = fs::remove_file(&tmp); // our own unused file
            return Err(err);
        }
        Ok(Some(Self { file, path }))
    }

    /// Ops `start..end` are about to be copied. Flushed to the disk, so what
    /// the copy leaves behind is always known to be ours.
    pub(crate) fn start(&mut self, start: usize, end: usize) {
        self.note(&format!("start\t{start}\t{end}"), true);
    }

    /// The data of `start..end` is copied; the originals go next.
    pub(crate) fn copied(&mut self, start: usize, end: usize) {
        self.note(&format!("copied\t{start}\t{end}"), true);
    }

    /// The first `count` ops are done.
    pub(crate) fn done(&mut self, count: usize) {
        self.note(&format!("done\t{count}"), false);
    }

    fn note(&mut self, line: &str, flush: bool) {
        let mut result = self.file.write_all(seal(line).as_bytes());
        if flush {
            result = result.and_then(|()| self.file.sync_data());
        }
        if let Err(err) = result {
            log::warn!("could not write {}: {err}", self.path.display());
        }
    }

    /// The job is over: removes the journal.
    pub(crate) fn finish(self) {
        if let Err(err) = fs::remove_file(&self.path) {
            log::warn!("could not remove {}: {err}", self.path.display());
        }
    }
}

/// Jobs in `dir` that were cut off, oldest first. Journals of jobs running
/// in another window are skipped.
pub fn find_interrupted(dir: &Path) -> Vec<Interrupted> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new(); // nothing was ever copied
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.extension().is_some_and(|e| e == EXTENSION))
        .collect();
    paths.sort();
    paths.into_iter().filter_map(open).collect()
}

fn open(path: PathBuf) -> Option<Interrupted> {
    let mut file = OpenOptions::new().read(true).write(true).open(&path).ok()?;
    file.try_lock().ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let journal = Journal { file, path };
    match parse(&bytes) {
        Some((ops, done, group)) if done < ops.len() => Some(Interrupted {
            journal,
            ops,
            done,
            group,
        }),
        // Never started, or finished just before the crash.
        _ => {
            journal.finish();
            None
        }
    }
}

type State = (Vec<Op>, usize, Option<Group>);

/// The plan and how far it got; `None` if the plan is incomplete.
fn parse(bytes: &[u8]) -> Option<State> {
    let mut lines = bytes.split_inclusive(|b| *b == b'\n').map_while(unseal);
    if lines.next()? != HEADER {
        return None;
    }
    let mut ops = Vec::new();
    loop {
        match lines.next()? {
            "begin" => break,
            line => ops.push(decode(line)?),
        }
    }
    let mut done = 0;
    let mut group: Option<Group> = None;
    for line in lines {
        let mut fields = line.split('\t');
        let kind = fields.next()?;
        let numbers: Vec<usize> = fields.map_while(|f| f.parse().ok()).collect();
        match (kind, numbers.as_slice()) {
            ("done", &[count]) if count <= ops.len() => done = count,
            ("start" | "copied", &[start, end]) if start < end && end <= ops.len() => {
                group = Some(Group {
                    start,
                    end,
                    copied: kind == "copied",
                });
            }
            _ => break,
        }
    }
    let group = group.filter(|g| g.end > done);
    Some((ops, done, group))
}

/// Copies, and moves that may end up on another volume.
fn may_copy(op: &Op) -> bool {
    match op {
        Op::Copy { .. } => true,
        Op::Move { from, to } => from.parent() != to.parent(),
        _ => false,
    }
}

fn encode(op: &Op) -> Option<String> {
    let (kind, paths): (&str, &[&PathBuf]) = match op {
        Op::Copy { from, to } => ("copy", &[from, to]),
        Op::Move { from, to } => ("move", &[from, to]),
        Op::Trash { path } => ("trash", &[path]),
        Op::Restore { path } => ("restore", &[path]),
        Op::CreateDir { path } => ("mkdir", &[path]),
        Op::RemoveDir { path } => ("rmdir", &[path]),
        _ => return None,
    };
    let mut line = kind.to_owned();
    for path in paths {
        line.push('\t');
        line.push_str(&escape(path.to_str()?));
    }
    Some(line)
}

fn decode(line: &str) -> Option<Op> {
    let mut fields = line.split('\t');
    let kind = fields.next()?;
    let mut path = || Some(PathBuf::from(unescape(fields.next()?)?));
    Some(match kind {
        "copy" => Op::Copy {
            from: path()?,
            to: path()?,
        },
        "move" => Op::Move {
            from: path()?,
            to: path()?,
        },
        "trash" => Op::Trash { path: path()? },
        "restore" => Op::Restore { path: path()? },
        "mkdir" => Op::CreateDir { path: path()? },
        "rmdir" => Op::RemoveDir { path: path()? },
        _ => return None,
    })
}

fn escape(text: &str) -> String {
    text.replace('%', "%25")
        .replace('\t', "%09")
        .replace('\n', "%0A")
        .replace('\r', "%0D")
}

fn unescape(text: &str) -> Option<String> {
    let mut parts = text.split('%');
    let mut out = parts.next()?.to_owned();
    for part in parts {
        let (code, rest) = part.split_at_checked(2)?;
        out.push(char::from(u8::from_str_radix(code, 16).ok()?));
        out.push_str(rest);
    }
    Some(out)
}

fn checksum(line: &str) -> u32 {
    let mut crc = flate2::Crc::new();
    crc.update(line.as_bytes());
    crc.sum()
}

fn seal(line: &str) -> String {
    format!("{:08x} {line}\n", checksum(line))
}

/// The line without its checksum, if it is whole.
fn unseal(line: &[u8]) -> Option<&str> {
    let line = std::str::from_utf8(line).ok()?.strip_suffix('\n')?;
    let (sum, line) = line.split_once(' ')?;
    (u32::from_str_radix(sum, 16).ok()? == checksum(line)).then_some(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    fn ops() -> Vec<Op> {
        vec![
            Op::Move {
                from: p("d/a"),
                to: p("d/.ferrite-replaced-1-0-a"),
            },
            Op::Trash {
                path: p("d/.ferrite-replaced-1-0-a"),
            },
            Op::Copy {
                from: p("s/50% off\t.txt"),
                to: p("d/ünï.txt"),
            },
        ]
    }

    #[test]
    fn a_crash_leaves_a_journal_with_the_state_so_far() {
        let tmp = tempfile::tempdir().unwrap();
        let mut journal = Journal::create(tmp.path(), &ops()).unwrap().unwrap();
        journal.done(1);
        journal.done(2);
        journal.start(2, 3);
        assert!(find_interrupted(tmp.path()).is_empty(), "still running");
        drop(journal);
        let mut found = find_interrupted(tmp.path());
        assert_eq!(found.len(), 1);
        let job = found.pop().unwrap();
        assert_eq!(job.ops, ops());
        assert_eq!(job.done, 2);
        let group = Group {
            start: 2,
            end: 3,
            copied: false,
        };
        assert_eq!(job.group, Some(group));
        assert_eq!(job.describe(), "Copied 50% off\t.txt to d");
        job.dismiss();
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0);
    }

    #[test]
    fn finished_jobs_and_harmless_ones_leave_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let rename = [ops().remove(0)];
        assert!(Journal::create(tmp.path(), &rename).unwrap().is_none());
        let mut journal = Journal::create(tmp.path(), &ops()).unwrap().unwrap();
        journal.done(3);
        drop(journal); // cut off just before the file was removed
        assert!(find_interrupted(tmp.path()).is_empty());
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0);
    }

    #[test]
    fn torn_lines_and_what_follows_are_ignored() {
        let mut text = seal(HEADER);
        for op in ops() {
            text.push_str(&seal(&encode(&op).unwrap()));
        }
        let plan = text.len();
        text.push_str(&seal("begin"));
        text.push_str(&seal("done\t1"));
        let good = text.len();
        text.push_str(&seal("done\t2"));
        assert_eq!(parse(text.as_bytes()).unwrap().1, 2);
        // Cut anywhere, the state is one that was really written.
        for cut in 0..text.len() {
            match parse(&text.as_bytes()[..cut]) {
                None => assert!(cut < good),
                Some((parsed, done, _)) => {
                    assert!(cut > plan);
                    assert_eq!(parsed, ops());
                    assert_eq!(done, usize::from(cut >= good));
                }
            }
        }
        let mut garbled = text[..good].to_owned();
        garbled.push_str("00000000 done\t2\n");
        garbled.push_str(&seal("done\t3"));
        assert_eq!(parse(garbled.as_bytes()).unwrap().1, 1);
    }
}
