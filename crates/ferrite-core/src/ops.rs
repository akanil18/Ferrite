//! File operations. Every [`Op`] has an inverse, so any batch can be undone
//! and redone. Deleting always goes to the system trash, never permanently.
//!
//! A batch runs as a transaction: if one step fails, the steps already done
//! are rolled back (in reverse) before the error is reported.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::copy::{self, Control, CopyError, Mode};
use crate::journal::{Group, Interrupted, Journal};
use crate::remote::{self, exists};

/// One primitive, re-executable file operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// Copy a file or folder (recursively) to a path that does not exist.
    Copy { from: PathBuf, to: PathBuf },
    /// Move or rename to a path that does not exist.
    Move { from: PathBuf, to: PathBuf },
    /// Send to the system trash.
    Trash { path: PathBuf },
    /// Bring back the most recently trashed item that lived at `path`.
    Restore { path: PathBuf },
    /// Create an empty folder.
    CreateDir { path: PathBuf },
    /// Remove a folder we created (trashed if it is no longer empty).
    RemoveDir { path: PathBuf },
    /// Create a zip archive of `sources` at `dest`.
    Zip {
        sources: Vec<PathBuf>,
        dest: PathBuf,
    },
    /// Create a new file: a copy of `template` if given, else `data`.
    CreateFile {
        path: PathBuf,
        template: Option<PathBuf>,
        data: Vec<u8>,
    },
    /// Create a shortcut (`.lnk`) on Windows, a symlink elsewhere.
    Link { target: PathBuf, path: PathBuf },
    /// Extract `inner` of `archive` (all of it when empty) to `dest`.
    Extract {
        archive: PathBuf,
        inner: String,
        dest: PathBuf,
    },
    /// Set read-only and hidden (`to`); `from` is what they were, for undo.
    SetAttributes {
        path: PathBuf,
        to: (bool, bool),
        from: (bool, bool),
    },
}

impl Op {
    /// The operation that undoes this one.
    pub fn inverse(&self) -> Op {
        match self {
            Op::Copy { to, .. } => Op::Trash { path: to.clone() },
            Op::Move { from, to } => Op::Move {
                from: to.clone(),
                to: from.clone(),
            },
            Op::Trash { path } => Op::Restore { path: path.clone() },
            Op::Restore { path } => Op::Trash { path: path.clone() },
            Op::CreateDir { path } => Op::RemoveDir { path: path.clone() },
            Op::RemoveDir { path } => Op::CreateDir { path: path.clone() },
            Op::Zip { dest, .. } | Op::Extract { dest, .. } => Op::Trash { path: dest.clone() },
            Op::CreateFile { path, .. } | Op::Link { path, .. } => Op::Trash { path: path.clone() },
            Op::SetAttributes { path, to, from } => Op::SetAttributes {
                path: path.clone(),
                to: *from,
                from: *to,
            },
        }
    }

    /// Folders whose contents this operation changes (to refresh listings).
    pub fn touched_dirs(&self) -> Vec<PathBuf> {
        let parent = |p: &Path| p.parent().map(Path::to_path_buf);
        match self {
            Op::Copy { to, .. } => parent(to).into_iter().collect(),
            Op::Move { from, to } => parent(from).into_iter().chain(parent(to)).collect(),
            Op::Trash { path }
            | Op::Restore { path }
            | Op::CreateDir { path }
            | Op::RemoveDir { path } => parent(path).into_iter().collect(),
            Op::Zip { dest, .. } | Op::Extract { dest, .. } => parent(dest).into_iter().collect(),
            Op::CreateFile { path, .. }
            | Op::Link { path, .. }
            | Op::SetAttributes { path, .. } => parent(path).into_iter().collect(),
        }
    }
}

/// Where trashed files go. The real one is the system trash; tests use a
/// folder so they never touch the user's trash.
pub trait TrashBackend: Send + Sync {
    fn trash(&self, path: &Path) -> io::Result<()>;
    fn restore(&self, path: &Path) -> io::Result<()>;
}

/// The system trash (Recycle Bin on Windows) via the `trash` crate.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemTrash;

impl TrashBackend for SystemTrash {
    /// On NTFS, items go straight into the Recycle Bin folder (one rename,
    /// however big); anything else goes through the shell.
    fn trash(&self, path: &Path) -> io::Result<()> {
        if crate::recycle_bin::recycle(path)? {
            return Ok(());
        }
        // macOS: into ~/.Trash ourselves, so undo can put it back (#1).
        #[cfg(target_os = "macos")]
        if let Some(home) = crate::named_trash::home_trash()
            && crate::named_trash::same_volume(path, home.dir())
        {
            return home.trash(path);
        }
        trash::delete(path).map_err(io::Error::other)
    }

    #[cfg(any(
        windows,
        all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        )
    ))]
    fn restore(&self, path: &Path) -> io::Result<()> {
        if crate::recycle_bin::restore(path)? {
            return Ok(());
        }
        let name = path.file_name().unwrap_or_default();
        let parent = path.parent().unwrap_or(Path::new(""));
        let item = trash::os_limited::list()
            .map_err(io::Error::other)?
            .into_iter()
            .filter(|i| i.name == name && i.original_parent == parent)
            .max_by_key(|i| i.time_deleted)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "not found in the trash"))?;
        trash::os_limited::restore_all([item]).map_err(io::Error::other)
    }

    #[cfg(not(any(
        windows,
        all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        )
    )))]
    fn restore(&self, path: &Path) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        if let Some(home) = crate::named_trash::home_trash()
            && home.holds(path)
        {
            return home.restore(path);
        }
        let _ = path;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "only items Ferrite moved to the trash in this session can be put back \
             on this system (items on other volumes can't); use Finder's Put Back",
        ))
    }
}

/// A trash that moves items into a folder; for tests.
#[derive(Clone, Debug)]
pub struct FolderTrash {
    pub dir: PathBuf,
}

impl FolderTrash {
    fn slot(&self, path: &Path) -> PathBuf {
        use std::hash::{Hash, Hasher};
        // A hash keeps slots short, however long the path.
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        path.hash(&mut hasher);
        self.dir.join(format!("{:016x}", hasher.finish()))
    }
}

impl TrashBackend for FolderTrash {
    fn trash(&self, path: &Path) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let slot = self.slot(path);
        if slot.exists() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "already in test trash",
            ));
        }
        fs::rename(path, slot)
    }

    fn restore(&self, path: &Path) -> io::Result<()> {
        if path.exists() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "something is in the way",
            ));
        }
        fs::rename(self.slot(path), path)
    }
}

/// A batch failed. Everything done before the failure was rolled back
/// (unless `rollback_error` says that failed too).
#[derive(Debug)]
pub struct OpError {
    pub op: Op,
    pub error: io::Error,
    pub rollback_error: Option<io::Error>,
}

impl std::fmt::Display for OpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", describe(&self.op), self.error)?;
        if let Some(e) = &self.rollback_error {
            write!(f, " (and undoing the earlier steps failed: {e})")?;
        }
        Ok(())
    }
}

/// Runs `ops` in order as one transaction.
pub fn execute(ops: &[Op], trash: &dyn TrashBackend) -> Result<(), OpError> {
    Runner::new(trash, &Control::default()).run(ops)
}

/// Runs batches as transactions, with progress, pause and cancel through
/// its [`Control`] and, optionally, a journal that survives a crash.
pub struct Runner<'a> {
    trash: &'a dyn TrashBackend,
    control: &'a Control,
    /// Compare every copied file with its original.
    pub verify: bool,
    /// Where to keep journals; `None` for no crash safety.
    pub journal_dir: Option<&'a Path>,
    rename: fn(&Path, &Path) -> io::Result<()>,
}

/// Why a batch stopped.
struct Failure {
    /// Ops before this one are done and need rolling back.
    done: usize,
    /// The op that failed.
    at: usize,
    error: io::Error,
    /// Cleaning up after the failed op itself failed too.
    cleanup_error: Option<io::Error>,
}

impl Failure {
    fn new(at: usize, error: io::Error) -> Self {
        Self {
            done: at,
            at,
            error,
            cleanup_error: None,
        }
    }

    fn into_error(self, ops: &[Op], rollback_error: Option<io::Error>) -> OpError {
        OpError {
            op: ops[self.at].clone(),
            error: self.error,
            rollback_error: rollback_error.or(self.cleanup_error),
        }
    }
}

impl<'a> Runner<'a> {
    pub fn new(trash: &'a dyn TrashBackend, control: &'a Control) -> Self {
        Self {
            trash,
            control,
            verify: false,
            journal_dir: None,
            rename: |from, to| fs::rename(from, to),
        }
    }

    /// Runs `ops`; if one fails (or the job is cancelled), everything done
    /// before it is rolled back.
    pub fn run(&self, ops: &[Op]) -> Result<(), OpError> {
        let mut journal = self.journal_dir.and_then(|dir| {
            Journal::create(dir, ops).unwrap_or_else(|err| {
                log::warn!("no crash journal for this job: {err}");
                None
            })
        });
        let result = self.steps(ops, 0, None, false, &mut journal);
        let result = result.map_err(|failure| {
            let rollback_error = self.roll_back_ops(&ops[..failure.done]);
            failure.into_error(ops, rollback_error)
        });
        if let Some(journal) = journal {
            journal.finish();
        }
        result
    }

    /// Goes on with a batch a crash interrupted. If that fails nothing is
    /// rolled back and the journal stays, so it can be tried again.
    pub fn resume(&self, job: Interrupted) -> Result<(), OpError> {
        let Interrupted {
            journal,
            ops,
            done,
            group,
        } = job;
        let mut journal = Some(journal);
        self.steps(&ops, done, group, true, &mut journal)
            .map_err(|failure| failure.into_error(&ops, None))?;
        if let Some(journal) = journal {
            journal.finish();
        }
        Ok(())
    }

    /// Undoes what a batch did before a crash interrupted it. Unfinished
    /// copies go to the trash. Goes on after errors and returns the first.
    pub fn roll_back(&self, job: Interrupted) -> io::Result<()> {
        let mut first_error = None;
        let mut attempt = |result: io::Result<()>| {
            if let Err(err) = result {
                first_error.get_or_insert(err);
            }
        };
        let mut done = job.done;
        if let Some(group) = &job.group {
            for (from, to) in pairs(&job.ops[group.start..group.end]) {
                if group.copied && !exists(&from) {
                    attempt(self.restore(&from));
                }
                // Only drop the copy when the original is there.
                if exists(&to) && exists(&from) {
                    attempt(self.trash(&to));
                }
            }
            done = group.start;
        } else {
            // Steps that finished after the journal last reached the disk.
            while job.ops.get(done).is_some_and(is_complete) {
                done += 1;
            }
        }
        for op in job.ops[..done].iter().rev() {
            attempt(run(&op.inverse(), self));
        }
        job.journal.finish();
        first_error.map_or(Ok(()), Err)
    }

    /// Runs inverses, newest first, stopping at the first error. Never
    /// paused or cancelled: a half rolled back batch is worse.
    fn roll_back_ops(&self, ops: &[Op]) -> Option<io::Error> {
        let control = Control::default();
        let quiet = Runner {
            control: &control,
            verify: false,
            journal_dir: None,
            ..*self
        };
        ops.iter()
            .rev()
            .find_map(|done| run(&done.inverse(), &quiet).err())
    }

    /// Runs `ops[i..]`. `group` is a copy that was interrupted at `i`; when
    /// `resuming`, steps that turn out to be done already are skipped.
    fn steps(
        &self,
        ops: &[Op],
        mut i: usize,
        mut group: Option<Group>,
        resuming: bool,
        journal: &mut Option<Journal>,
    ) -> Result<(), Failure> {
        self.control.set_steps(i, ops.len());
        while i < ops.len() {
            self.control
                .checkpoint()
                .map_err(|error| Failure::new(i, error))?;
            i = if let Some(group) = group.take() {
                self.run_group(ops, group, Mode::Resume, journal)?;
                group.end
            } else if resuming && is_complete(&ops[i]) {
                i + 1
            } else {
                self.next_step(ops, i, journal)?
            };
            if let Some(journal) = journal {
                journal.done(i);
            }
            self.control.set_steps(i, ops.len());
        }
        Ok(())
    }

    /// Runs the op at `i`, together with the ones after it that can be
    /// copied at the same time. Returns the index of the next op.
    fn next_step(
        &self,
        ops: &[Op],
        i: usize,
        journal: &mut Option<Journal>,
    ) -> Result<usize, Failure> {
        let fail = |error| Failure::new(i, error);
        match &ops[i] {
            Op::Copy { to, .. } => ensure_free(to).map_err(fail)?,
            Op::Move { from, to } => {
                if self.try_rename(from, to).map_err(fail)? {
                    return Ok(i + 1);
                }
            }
            op => {
                run(op, self).map_err(fail)?;
                return Ok(i + 1);
            }
        }
        let group = Group {
            start: i,
            end: group_end(ops, i),
            copied: false,
        };
        self.run_group(ops, group, Mode::Fresh, journal)?;
        Ok(group.end)
    }

    /// Renames; `false` when the data has to be copied (another volume).
    fn try_rename(&self, from: &Path, to: &Path) -> io::Result<bool> {
        // On case-insensitive systems `to` "exists" when only the case
        // changes (a.txt -> A.txt): that is the file itself.
        if !only_case_differs(from, to) {
            ensure_free(to)?;
        }
        if touches_remote(from, to) {
            return match remote::rename(from, to) {
                Some(renamed) => renamed.map(|()| true),
                None if remote::try_exists(from)? => Ok(false),
                None => Err(io::ErrorKind::NotFound.into()),
            };
        }
        match (self.rename)(from, to) {
            Ok(()) => Ok(true),
            Err(_) if exists(from) && to.parent().is_some_and(Path::exists) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Copies a group of ops at once. Moves then send the originals to the
    /// trash.
    fn run_group(
        &self,
        ops: &[Op],
        group: Group,
        mode: Mode,
        journal: &mut Option<Journal>,
    ) -> Result<(), Failure> {
        let Group { start, end, copied } = group;
        let pairs = pairs(&ops[start..end]);
        if !copied {
            if let (Mode::Fresh, Some(journal)) = (mode, journal.as_mut()) {
                journal.start(start, end);
            }
            self.copy_pairs(&pairs, mode).map_err(|e| Failure {
                done: start,
                ..Failure::new(start + e.pair, e.error)
            })?;
        }
        if !matches!(ops[start], Op::Move { .. }) {
            return Ok(());
        }
        if let (false, Some(journal)) = (copied, journal.as_mut()) {
            journal.copied(start, end);
        }
        for (n, (from, _)) in pairs.iter().enumerate() {
            if mode == Mode::Resume && !exists(from) {
                continue;
            }
            if let Err(error) = self.trash(from) {
                let cleanup_error = match mode {
                    Mode::Fresh => self.take_back(&pairs, n),
                    Mode::Resume => None,
                };
                return Err(Failure {
                    done: start,
                    at: start + n,
                    error,
                    cleanup_error,
                });
            }
        }
        Ok(())
    }

    fn copy_pairs(&self, pairs: &[(PathBuf, PathBuf)], mode: Mode) -> Result<(), CopyError> {
        let discard = |path: &Path| self.trash(path);
        if !pairs.iter().any(|(from, to)| touches_remote(from, to)) {
            return copy::copy_all(pairs, mode, self.verify, self.control, &discard);
        }
        for (pair, (from, to)) in pairs.iter().enumerate() {
            // Remote copies start over instead of comparing every file.
            let cleared = if mode == Mode::Resume && exists(to) {
                discard(to)
            } else {
                Ok(())
            };
            cleared
                .and_then(|()| remote::copy(from, to, self.control))
                .map_err(|error| CopyError { pair, error })?;
        }
        Ok(())
    }

    /// To the system trash, or the one of the server the item is on.
    fn trash(&self, path: &Path) -> io::Result<()> {
        remote::trash(path).unwrap_or_else(|| self.trash.trash(path))
    }

    fn restore(&self, path: &Path) -> io::Result<()> {
        remote::restore(path).unwrap_or_else(|| self.trash.restore(path))
    }

    /// A move across volumes could not trash original number `trashed`:
    /// brings the ones before it back and removes the copies.
    fn take_back(&self, pairs: &[(PathBuf, PathBuf)], trashed: usize) -> Option<io::Error> {
        let mut first_error = None;
        for (n, (from, to)) in pairs.iter().enumerate() {
            let restored = if n < trashed {
                self.restore(from)
            } else {
                Ok(())
            };
            // Keep the copy if the original did not come back.
            if let Err(err) = restored.and_then(|()| self.trash(to)) {
                first_error.get_or_insert(err);
            }
        }
        first_error
    }
}

fn touches_remote(from: &Path, to: &Path) -> bool {
    remote::is_remote(from) || remote::is_remote(to)
}

fn pairs(ops: &[Op]) -> Vec<(PathBuf, PathBuf)> {
    ops.iter()
        .filter_map(|op| match op {
            Op::Copy { from, to } | Op::Move { from, to } => Some((from.clone(), to.clone())),
            _ => None,
        })
        .collect()
}

/// End of the run of ops from `start` that can be copied together: the same
/// kind, into the same folder (moves also out of the same folder), to paths
/// that are free, and from sources no earlier op of the run changes.
fn group_end(ops: &[Op], start: usize) -> usize {
    let (Op::Copy { from: a, to: first } | Op::Move { from: a, to: first }) = &ops[start] else {
        return start + 1;
    };
    if touches_remote(a, first) {
        return start + 1;
    }
    let is_copy = matches!(ops[start], Op::Copy { .. });
    let into = first.parent();
    let mut made: HashSet<&Path> = HashSet::from([first.as_path()]);
    let mut end = start + 1;
    for op in &ops[end..] {
        let (from, to) = match op {
            Op::Copy { from, to } if is_copy => (from, to),
            Op::Move { from, to } if !is_copy && from.parent() == a.parent() => (from, to),
            _ => break,
        };
        if touches_remote(from, to) {
            break; // these fail and roll back one by one
        }
        // The source is, is in, or contains something this run creates.
        let depends = from.ancestors().any(|p| made.contains(p))
            || into.is_some_and(|dir| dir.starts_with(from));
        if to.parent() != into || depends || exists(to) || !made.insert(to) {
            break;
        }
        end += 1;
    }
    end
}

/// True if an atomic step has nothing left to do. Used after a crash, when
/// the last steps may have run without being journaled. Copies are never
/// judged by looks.
fn is_complete(op: &Op) -> bool {
    match op {
        Op::Move { from: path, .. } | Op::Trash { path } | Op::RemoveDir { path } => !exists(path),
        Op::Restore { path } => exists(path),
        Op::CreateDir { path } => path.is_dir(),
        _ => false,
    }
}

fn ensure_free(path: &Path) -> io::Result<()> {
    if remote::try_exists(path)? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists", path.display()),
        ));
    }
    Ok(())
}

/// True on Windows and macOS when `from` and `to` name the same entry in
/// the same folder with different letter case.
fn only_case_differs(from: &Path, to: &Path) -> bool {
    cfg!(any(windows, target_os = "macos"))
        && from != to
        && from.parent() == to.parent()
        && match (from.file_name(), to.file_name()) {
            (Some(a), Some(b)) => {
                a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
            }
            _ => false,
        }
}

/// Runs an op other than copy, move, trash and restore on a remote path;
/// `None` if it is a local one.
fn run_remote(op: &Op) -> Option<io::Result<()>> {
    let path = match op {
        Op::CreateDir { path } => {
            return remote::is_remote(path).then(|| {
                ensure_free(path)?;
                remote::create_dir(path).unwrap_or(Ok(()))
            });
        }
        Op::RemoveDir { path } => return remote::remove_dir(path),
        Op::CreateFile {
            path,
            template,
            data,
        } => {
            return remote::is_remote(path).then(|| {
                let bytes = match template {
                    Some(t) => fs::read(t)?,
                    None => data.clone(),
                };
                remote::create_file(path, &bytes).unwrap_or(Ok(()))
            });
        }
        Op::Copy { .. } | Op::Move { .. } | Op::Trash { .. } | Op::Restore { .. } => return None,
        Op::Zip { sources, dest } => sources
            .iter()
            .chain([dest])
            .find(|p| remote::is_remote(p))?,
        Op::Link { target, path } => [target, path].into_iter().find(|p| remote::is_remote(p))?,
        Op::Extract { archive, dest, .. } => {
            [archive, dest].into_iter().find(|p| remote::is_remote(p))?
        }
        Op::SetAttributes { path, .. } => Some(path).filter(|p| remote::is_remote(p))?,
    };
    Some(Err(io::Error::new(
        io::ErrorKind::Unsupported,
        format!(
            "{} is remote: copy it to this computer first",
            path.display()
        ),
    )))
}

/// Runs one op on its own.
fn run(op: &Op, runner: &Runner) -> io::Result<()> {
    let trash = runner.trash;
    if let Some(done) = run_remote(op) {
        return done;
    }
    match op {
        Op::Copy { .. } | Op::Move { .. } => runner
            .next_step(std::slice::from_ref(op), 0, &mut None)
            .map(|_| ())
            .map_err(|failure| failure.error),
        Op::Trash { path } => runner.trash(path),
        Op::Restore { path } => runner.restore(path),
        Op::CreateDir { path } => {
            ensure_free(path)?;
            fs::create_dir(path)
        }
        Op::RemoveDir { path } => match fs::remove_dir(path) {
            Ok(()) => Ok(()),
            Err(_) if path.is_dir() => trash.trash(path),
            Err(e) => Err(e),
        },
        Op::Zip { sources, dest } => {
            ensure_free(dest)?;
            write_zip(sources, dest).inspect_err(|_| {
                let _ = fs::remove_file(dest); // our own partial output
            })
        }
        Op::CreateFile {
            path,
            template,
            data,
        } => create_file(path, template.as_deref(), data),
        Op::Link { target, path } => {
            ensure_free(path)?;
            make_link(target, path)
        }
        Op::Extract {
            archive,
            inner,
            dest,
        } => crate::archive::extract(archive, inner, dest, &|p| trash.trash(p)),
        Op::SetAttributes { path, to, .. } => crate::properties::set_attrs(path, to.0, to.1),
    }
}

fn create_file(path: &Path, template: Option<&Path>, data: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let bytes = match template {
        Some(t) => fs::read(t)?,
        None => data.to_vec(),
    };
    // create_new refuses to replace anything already there.
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(&bytes).inspect_err(|_| {
        drop(fs::remove_file(path));
    })
}

#[cfg(windows)]
fn make_link(target: &Path, path: &Path) -> io::Result<()> {
    let ids = crate::shortcut::id_list(target);
    let bytes = crate::shortcut::write(target, target.is_dir(), ids.as_deref());
    create_file(path, None, &bytes)
}

#[cfg(unix)]
fn make_link(target: &Path, path: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, path)
}

#[cfg(not(any(windows, unix)))]
fn make_link(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::other("links are not supported here"))
}

/// Where a new shortcut to `target` goes in `dir`: `name - Shortcut.lnk`
/// on Windows, `name (link)` elsewhere.
pub fn link_name(target: &Path) -> String {
    let name = file_name(target);
    if cfg!(windows) {
        format!("{name} - Shortcut.lnk")
    } else {
        format!("{name} (link)")
    }
}

fn write_zip(sources: &[PathBuf], dest: &Path) -> io::Result<()> {
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    let file = fs::File::create(dest)?;
    let mut zip = zip::ZipWriter::new(file);
    let options = SimpleFileOptions::default();
    let mut stack: Vec<(PathBuf, String)> = sources
        .iter()
        .filter_map(|p| Some((p.clone(), p.file_name()?.to_string_lossy().into_owned())))
        .collect();
    while let Some((path, name)) = stack.pop() {
        if path.is_dir() {
            zip.add_directory(format!("{name}/"), options)
                .map_err(io::Error::other)?;
            for entry in fs::read_dir(&path)? {
                let entry = entry?;
                let child = format!("{name}/{}", entry.file_name().to_string_lossy());
                stack.push((entry.path(), child));
            }
        } else {
            zip.start_file(name, options).map_err(io::Error::other)?;
            zip.write_all(&fs::read(&path)?)?;
        }
    }
    zip.finish().map_err(io::Error::other)?;
    Ok(())
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

fn dir_name(p: &Path) -> String {
    p.parent().map(file_name).unwrap_or_default()
}

/// Short human description of one operation.
pub fn describe(op: &Op) -> String {
    match op {
        Op::Copy { from, to } => format!("Copied {} to {}", file_name(from), dir_name(to)),
        Op::Move { from, to } if from.parent() == to.parent() => {
            format!("Renamed {} to {}", file_name(from), file_name(to))
        }
        Op::Move { from, to } => format!("Moved {} to {}", file_name(from), dir_name(to)),
        Op::Trash { path } => format!("Moved {} to the trash", file_name(path)),
        Op::Restore { path } => format!("{} is back in {}", file_name(path), dir_name(path)),
        Op::CreateDir { path } => format!("Created folder {}", file_name(path)),
        Op::RemoveDir { path } => format!("Removed folder {}", file_name(path)),
        Op::Zip { dest, .. } | Op::CreateFile { path: dest, .. } => {
            format!("Created {}", file_name(dest))
        }
        Op::Link { target, path } => {
            format!("Created {} to {}", file_name(path), file_name(target))
        }
        Op::Extract { archive, dest, .. } => {
            format!("Extracted {} to {}", file_name(archive), dir_name(dest))
        }
        Op::SetAttributes { path, .. } => format!("Changed the attributes of {}", file_name(path)),
    }
}

/// Toast text for a whole batch: one op is described as is; many ops of one
/// kind are counted ("Moved 3 items to archive").
pub fn describe_batch(ops: &[Op]) -> String {
    let items = |n: usize| {
        if n == 1 {
            "1 item".to_owned()
        } else {
            format!("{n} items")
        }
    };
    let kept: Vec<Op>;
    let ops = if ops.iter().any(is_bookkeeping) {
        kept = ops.iter().filter(|o| !is_bookkeeping(o)).cloned().collect();
        &kept[..]
    } else {
        ops
    };
    let n = ops.len();
    match ops {
        [] => "Nothing to do".to_owned(),
        [op] => describe(op),
        [Op::Copy { to, .. }, ..] if ops.iter().all(|o| matches!(o, Op::Copy { .. })) => {
            format!("Copied {} to {}", items(n), dir_name(to))
        }
        [Op::Move { from, to }, ..] if ops.iter().all(|o| matches!(o, Op::Move { .. })) => {
            if from.parent() == to.parent() {
                format!("Renamed {}", items(n))
            } else {
                format!("Moved {} to {}", items(n), dir_name(to))
            }
        }
        _ if ops.iter().all(|o| matches!(o, Op::Trash { .. })) => {
            format!("Moved {} to the trash", items(n))
        }
        _ => format!("{n} changes"),
    }
}

/// Toast text after undoing a batch whose forward ops were `ops`
/// ("Undone: voice-lab is back in projects").
pub fn describe_undo(ops: &[Op]) -> String {
    match ops {
        [Op::Move { from, to }] if from.parent() == to.parent() => {
            format!(
                "Undone: {} is named {} again",
                file_name(to),
                file_name(from)
            )
        }
        [Op::Move { from: back, .. }] | [Op::Trash { path: back }] => {
            format!("Undone: {} is back in {}", file_name(back), dir_name(back))
        }
        [Op::Copy { to: gone, .. }]
        | [Op::Zip { dest: gone, .. }]
        | [Op::CreateFile { path: gone, .. }]
        | [Op::Link { path: gone, .. }]
        | [Op::Extract { dest: gone, .. }]
        | [Op::CreateDir { path: gone }]
        | [Op::Restore { path: gone }] => format!("Undone: removed {}", file_name(gone)),
        [Op::RemoveDir { path }] => format!("Undone: {} is back", file_name(path)),
        [Op::SetAttributes { path, .. }] => {
            format!("Undone: {} has its old attributes", file_name(path))
        }
        _ => format!("Undone: {} changes", ops.len()),
    }
}

/// Toast text after redoing a batch.
pub fn describe_redo(ops: &[Op]) -> String {
    match ops {
        [op] => format!("Redone: {}", describe(op)),
        _ => format!("Redone: {} changes", ops.len()),
    }
}

/// A destination in `dir` for `name` that does not clash with an existing
/// entry: `name`, then `name (copy).ext`, `name (copy 2).ext`, ...
pub fn unique_destination(dir: &Path, name: &str, exists: impl Fn(&Path) -> bool) -> PathBuf {
    let first = dir.join(name);
    if !exists(&first) {
        return first;
    }
    let (stem, ext) = split_ext(name);
    (1..)
        .map(|n| {
            let suffix = if n == 1 {
                " (copy)".to_owned()
            } else {
                format!(" (copy {n})")
            };
            dir.join(format!("{stem}{suffix}{ext}"))
        })
        .find(|p| !exists(p))
        .unwrap_or(first)
}

/// `"report.final.pdf"` -> `("report.final", ".pdf")`; dotfiles keep their name.
fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

/// Ops that copy (or move) `sources` into `dest_dir`, renaming on clashes.
/// Prefix of the name an overwritten entry is set aside under before it
/// goes to the trash.
pub const REPLACED_PREFIX: &str = ".ferrite-replaced-";

/// True for the set-aside steps of an overwrite, which toasts leave out.
pub fn is_bookkeeping(op: &Op) -> bool {
    let aside = |p: &Path| {
        p.file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with(REPLACED_PREFIX))
    };
    match op {
        Op::Move { to, .. } => aside(to),
        Op::Trash { path } => aside(path),
        _ => false,
    }
}

/// What to do when an item being copied or moved has the name of an entry
/// already in the destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnClash {
    /// Trash the existing entry (undo brings it back) and put the item there.
    Overwrite,
    /// Leave the item where it is.
    Skip,
    /// Give the item a free name, "name (copy).ext".
    KeepBoth,
}

/// Names of `sources` whose destination in `dest_dir` already exists, in
/// order: the ones a transfer would ask about. Copies into their own folder
/// are not clashes (they always get a new name).
pub fn transfer_clashes(sources: &[PathBuf], dest_dir: &Path, copy: bool) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for from in sources {
        let Some(name) = transferable(from, dest_dir, copy) else {
            continue;
        };
        let to = dest_dir.join(&name);
        if to != *from && exists(&to) && !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// The name `from` would have in `dest_dir`, or `None` when the transfer
/// would do nothing (a move into its own folder) or is impossible (into
/// itself).
fn transferable(from: &Path, dest_dir: &Path, copy: bool) -> Option<String> {
    let name = from.file_name()?.to_string_lossy().into_owned();
    if !copy && from.parent() == Some(dest_dir) || dest_dir.starts_with(from) {
        return None;
    }
    Some(name)
}

/// Plans copying or moving `sources` into `dest_dir`; clashing names get a
/// free name ("Keep both").
pub fn plan_transfer(sources: &[PathBuf], dest_dir: &Path, copy: bool) -> Vec<Op> {
    plan_transfer_with(sources, dest_dir, copy, |_| OnClash::KeepBoth)
}

/// Plans a transfer, asking `choose` what to do with each name that
/// clashes with an existing entry. Overwriting trashes the old entry first,
/// so undo restores it.
pub fn plan_transfer_with(
    sources: &[PathBuf],
    dest_dir: &Path,
    copy: bool,
    choose: impl Fn(&str) -> OnClash,
) -> Vec<Op> {
    let mut planned: Vec<PathBuf> = Vec::new();
    let mut ops = Vec::new();
    for from in sources {
        let Some(name) = transferable(from, dest_dir, copy) else {
            continue;
        };
        let first = dest_dir.join(&name);
        let taken = |p: &Path| exists(p) || planned.iter().any(|q| q == p);
        let mut choice = OnClash::KeepBoth;
        if first != *from && taken(&first) {
            choice = choose(&name);
            // Never trash what is being transferred, or something it lives
            // in, or an entry another source has just landed on.
            if choice == OnClash::Overwrite
                && (from.starts_with(&first) || planned.contains(&first))
            {
                choice = OnClash::KeepBoth;
            }
        }
        let to = match choice {
            OnClash::Skip => continue,
            OnClash::Overwrite => {
                // Set the old entry aside under a unique name and trash
                // that, so undo restores exactly it (the trash finds items
                // by their original path, which the new item also has).
                let aside = dest_dir.join(format!(
                    "{REPLACED_PREFIX}{}-{}-{name}",
                    std::process::id(),
                    ops.len()
                ));
                ops.push(Op::Move {
                    from: first.clone(),
                    to: aside.clone(),
                });
                ops.push(Op::Trash { path: aside });
                first
            }
            OnClash::KeepBoth => unique_destination(dest_dir, &name, taken),
        };
        planned.push(to.clone());
        // Out of an archive: extract (an archive is read-only, so a move
        // copies too).
        if !remote::is_remote(from)
            && from.symlink_metadata().is_err()
            && let Some((archive, inner)) = crate::archive::split(from)
        {
            ops.push(Op::Extract {
                archive,
                inner,
                dest: to,
            });
            continue;
        }
        ops.push(if copy {
            Op::Copy {
                from: from.clone(),
                to,
            }
        } else {
            Op::Move {
                from: from.clone(),
                to,
            }
        });
    }
    ops
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        tmp: tempfile::TempDir,
        trash: FolderTrash,
    }

    impl Fixture {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let trash = FolderTrash {
                dir: tmp.path().join(".test-trash"),
            };
            fs::create_dir(tmp.path().join("projects")).unwrap();
            fs::create_dir(tmp.path().join("archive")).unwrap();
            fs::create_dir(tmp.path().join("projects").join("voice-lab")).unwrap();
            fs::write(
                tmp.path()
                    .join("projects")
                    .join("voice-lab")
                    .join("notes.md"),
                "hi",
            )
            .unwrap();
            fs::write(tmp.path().join("projects").join("todo.txt"), "todo").unwrap();
            Self { tmp, trash }
        }
        fn p(&self, rel: &str) -> PathBuf {
            rel.split('/')
                .fold(self.tmp.path().to_path_buf(), |p, s| p.join(s))
        }
        fn run(&self, ops: &[Op]) -> Result<(), OpError> {
            execute(ops, &self.trash)
        }
        fn undo(&self, ops: &[Op]) -> Result<(), OpError> {
            let inverse: Vec<Op> = ops.iter().rev().map(Op::inverse).collect();
            execute(&inverse, &self.trash)
        }
    }

    #[test]
    fn inverse_of_inverse_is_identity() {
        let a = PathBuf::from("a");
        let b = PathBuf::from("b");
        for op in [
            Op::Move {
                from: a.clone(),
                to: b.clone(),
            },
            Op::Trash { path: a.clone() },
            Op::CreateDir { path: a.clone() },
        ] {
            assert_eq!(op.inverse().inverse(), op);
        }
        assert_eq!(
            Op::Copy {
                from: a.clone(),
                to: b.clone()
            }
            .inverse(),
            Op::Trash { path: b }
        );
    }

    #[test]
    fn move_and_undo() {
        let f = Fixture::new();
        let ops = [Op::Move {
            from: f.p("projects/voice-lab"),
            to: f.p("archive/voice-lab"),
        }];
        f.run(&ops).unwrap();
        assert!(f.p("archive/voice-lab/notes.md").exists());
        assert!(!f.p("projects/voice-lab").exists());
        f.undo(&ops).unwrap();
        assert!(f.p("projects/voice-lab/notes.md").exists());
        assert_eq!(describe_undo(&ops), "Undone: voice-lab is back in projects");
    }

    #[test]
    fn copy_folder_recursively_and_undo_trashes_the_copy() {
        let f = Fixture::new();
        let ops = [Op::Copy {
            from: f.p("projects/voice-lab"),
            to: f.p("archive/voice-lab"),
        }];
        f.run(&ops).unwrap();
        assert_eq!(
            fs::read_to_string(f.p("archive/voice-lab/notes.md")).unwrap(),
            "hi"
        );
        assert!(f.p("projects/voice-lab/notes.md").exists());
        f.undo(&ops).unwrap();
        assert!(!f.p("archive/voice-lab").exists());
        assert!(f.p("projects/voice-lab").exists());
    }

    #[test]
    fn trash_and_restore() {
        let f = Fixture::new();
        let ops = [Op::Trash {
            path: f.p("projects/todo.txt"),
        }];
        f.run(&ops).unwrap();
        assert!(!f.p("projects/todo.txt").exists());
        f.undo(&ops).unwrap();
        assert_eq!(
            fs::read_to_string(f.p("projects/todo.txt")).unwrap(),
            "todo"
        );
        // Redo works after undo.
        f.run(&ops).unwrap();
        assert!(!f.p("projects/todo.txt").exists());
    }

    #[test]
    fn create_dir_and_undo() {
        let f = Fixture::new();
        let ops = [Op::CreateDir { path: f.p("new") }];
        f.run(&ops).unwrap();
        assert!(f.p("new").is_dir());
        f.undo(&ops).unwrap();
        assert!(!f.p("new").exists());
    }

    #[test]
    fn create_files_from_data_or_template_and_undo() {
        let f = Fixture::new();
        fs::write(f.p("template.docx"), "TEMPLATE").unwrap();
        let ops = [
            Op::CreateFile {
                path: f.p("a.txt"),
                template: None,
                data: Vec::new(),
            },
            Op::CreateFile {
                path: f.p("b.zip"),
                template: None,
                data: b"PK".to_vec(),
            },
            Op::CreateFile {
                path: f.p("c.docx"),
                template: Some(f.p("template.docx")),
                data: Vec::new(),
            },
        ];
        f.run(&ops).unwrap();
        assert_eq!(fs::read(f.p("a.txt")).unwrap(), b"");
        assert_eq!(fs::read(f.p("b.zip")).unwrap(), b"PK");
        assert_eq!(fs::read(f.p("c.docx")).unwrap(), b"TEMPLATE");
        // Never replaces an existing file.
        assert!(f.run(&ops[..1]).is_err());
        f.undo(&ops).unwrap();
        assert!(!f.p("a.txt").exists() && !f.p("b.zip").exists() && !f.p("c.docx").exists());
    }

    #[test]
    fn links_point_at_their_target_and_undo() {
        let f = Fixture::new();
        fs::create_dir(f.p("docs")).unwrap();
        let path = f.p(&link_name(&f.p("docs")));
        let ops = [Op::Link {
            target: f.p("docs"),
            path: path.clone(),
        }];
        f.run(&ops).unwrap();
        if cfg!(windows) {
            let bytes = fs::read(&path).unwrap();
            assert_eq!(crate::shortcut::target(&bytes), Some(f.p("docs")));
        } else {
            assert_eq!(fs::read_link(&path).unwrap(), f.p("docs"));
        }
        f.undo(&ops).unwrap();
        assert!(fs::symlink_metadata(&path).is_err());
        assert!(f.p("docs").is_dir(), "the target stays");
    }

    #[test]
    fn undoing_a_created_folder_that_gained_files_trashes_it() {
        let f = Fixture::new();
        let ops = [Op::CreateDir { path: f.p("new") }];
        f.run(&ops).unwrap();
        fs::write(f.p("new/keep.txt"), "x").unwrap();
        f.undo(&ops).unwrap();
        assert!(!f.p("new").exists());
        assert!(
            f.trash.dir.read_dir().unwrap().next().is_some(),
            "contents went to trash"
        );
    }

    #[test]
    fn failure_rolls_back_earlier_steps() {
        let f = Fixture::new();
        let ops = [
            Op::Move {
                from: f.p("projects/todo.txt"),
                to: f.p("archive/todo.txt"),
            },
            Op::Move {
                from: f.p("projects/missing"),
                to: f.p("archive/missing"),
            },
        ];
        let err = f.run(&ops).unwrap_err();
        assert_eq!(err.op, ops[1]);
        assert!(err.rollback_error.is_none());
        assert!(
            f.p("projects/todo.txt").exists(),
            "first move was rolled back"
        );
        assert!(!f.p("archive/todo.txt").exists());
    }

    #[test]
    fn renames_that_only_change_case_work_and_undo() {
        let f = Fixture::new();
        let ops = [Op::Move {
            from: f.p("projects/todo.txt"),
            to: f.p("projects/TODO.txt"),
        }];
        f.run(&ops).unwrap();
        let names = |dir: &str| -> Vec<String> {
            fs::read_dir(f.p(dir))
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        };
        assert!(names("projects").contains(&"TODO.txt".to_owned()));
        assert!(!names("projects").contains(&"todo.txt".to_owned()));
        f.undo(&ops).unwrap();
        assert!(names("projects").contains(&"todo.txt".to_owned()));
    }

    #[test]
    fn never_overwrites() {
        let f = Fixture::new();
        fs::write(f.p("archive/todo.txt"), "other").unwrap();
        let ops = [Op::Move {
            from: f.p("projects/todo.txt"),
            to: f.p("archive/todo.txt"),
        }];
        let err = f.run(&ops).unwrap_err();
        assert_eq!(err.error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(
            fs::read_to_string(f.p("archive/todo.txt")).unwrap(),
            "other"
        );
        assert!(f.p("projects/todo.txt").exists());
    }

    /// A rename that fails as it does between two volumes.
    fn other_volume(_: &Path, _: &Path) -> io::Result<()> {
        Err(io::ErrorKind::CrossesDevices.into())
    }

    fn move_both(f: &Fixture) -> [Op; 2] {
        ["todo.txt", "voice-lab"].map(|n| Op::Move {
            from: f.p("projects").join(n),
            to: f.p("archive").join(n),
        })
    }

    #[test]
    fn moves_to_another_volume_copy_then_trash() {
        let f = Fixture::new();
        let control = Control::default();
        let mut runner = Runner::new(&f.trash, &control);
        runner.rename = other_volume;
        let ops = move_both(&f);
        runner.run(&ops).unwrap();
        assert!(f.p("archive/voice-lab/notes.md").exists());
        assert!(!f.p("projects/voice-lab").exists() && !f.p("projects/todo.txt").exists());
        assert_eq!(control.progress().steps, 2);
        assert_eq!(control.progress().files, 2);
    }

    /// Refuses to trash `voice-lab` where it came from (a file in use).
    struct Stubborn<'a>(&'a FolderTrash);

    impl TrashBackend for Stubborn<'_> {
        fn trash(&self, path: &Path) -> io::Result<()> {
            if path.ends_with("projects/voice-lab") {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            self.0.trash(path)
        }
        fn restore(&self, path: &Path) -> io::Result<()> {
            self.0.restore(path)
        }
    }

    #[test]
    fn a_move_whose_original_cannot_go_is_taken_back() {
        let f = Fixture::new();
        let control = Control::default();
        let trash = Stubborn(&f.trash);
        let mut runner = Runner::new(&trash, &control);
        runner.rename = other_volume;
        let ops = move_both(&f);
        let err = runner.run(&ops).unwrap_err();
        assert_eq!(err.op, ops[1]);
        assert!(err.rollback_error.is_none(), "{err}");
        assert!(f.p("projects/todo.txt").exists());
        assert!(f.p("projects/voice-lab/notes.md").exists());
        assert_eq!(fs::read_dir(f.p("archive")).unwrap().count(), 0);
    }

    #[test]
    fn cancelling_rolls_the_batch_back() {
        let f = Fixture::new();
        let slot: std::sync::Arc<std::sync::Mutex<Option<Control>>> = Default::default();
        let seen = std::sync::Arc::clone(&slot);
        let control = Control::with_waker(std::sync::Arc::new(move || {
            if let Some(c) = seen.lock().unwrap().take() {
                c.cancel();
            }
        }));
        std::thread::sleep(std::time::Duration::from_millis(120));
        *slot.lock().unwrap() = Some(control.clone());
        // The first progress report cancels.
        let err = Runner::new(&f.trash, &control)
            .run(&move_both(&f))
            .unwrap_err();
        assert_eq!(err.error.kind(), io::ErrorKind::Interrupted);
        assert!(f.p("projects/todo.txt").exists() && f.p("projects/voice-lab").exists());
        assert_eq!(fs::read_dir(f.p("archive")).unwrap().count(), 0);
    }

    #[test]
    fn remote_folders_take_part_in_every_operation_and_undo() {
        let f = Fixture::new();
        let served = f.p("served");
        fs::create_dir_all(served.join("www")).unwrap();
        let root = crate::remote::testing::serve("ops", &served);
        let www = root.join("www");
        let on_server = |p: &str| p.split('/').fold(served.clone(), |d, n| d.join(n));

        // Copy up, twice: the second time the name is taken.
        let up = plan_transfer(&[f.p("projects/voice-lab")], &www, true);
        f.run(&up).unwrap();
        assert_eq!(
            fs::read(on_server("www/voice-lab/notes.md")).unwrap(),
            b"hi"
        );
        assert_eq!(
            transfer_clashes(&[f.p("projects/voice-lab")], &www, true).len(),
            1
        );
        let again = plan_transfer(&[f.p("projects/voice-lab")], &www, true);
        f.run(&again).unwrap();
        assert!(on_server("www/voice-lab (copy)").is_dir());
        assert!(f.run(&up).is_err(), "never overwrites");
        f.undo(&again).unwrap();
        assert!(!on_server("www/voice-lab (copy)").exists());

        // Move down, and back up by undo.
        let down = plan_transfer(&[www.join("voice-lab")], &f.p("archive"), false);
        f.run(&down).unwrap();
        assert!(f.p("archive/voice-lab/notes.md").exists());
        assert!(!on_server("www/voice-lab").exists());
        f.undo(&down).unwrap();
        assert!(on_server("www/voice-lab/notes.md").exists());
        assert!(!f.p("archive/voice-lab").exists());

        // Folders, renames and the server's trash.
        let ops = [
            Op::CreateDir {
                path: root.join("new"),
            },
            Op::Move {
                from: www.join("voice-lab"),
                to: root.join("new").join("lab"),
            },
            Op::Trash {
                path: root.join("new").join("lab"),
            },
        ];
        f.run(&ops).unwrap();
        assert!(!on_server("new/lab").exists() && !on_server("www/voice-lab").exists());
        f.undo(&ops).unwrap();
        assert!(on_server("www/voice-lab/notes.md").exists() && !on_server("new").exists());

        // What can't work remotely says so and changes nothing.
        let zip = Op::Zip {
            sources: vec![www.clone()],
            dest: f.p("www.zip"),
        };
        let err = f.run(&[zip]).unwrap_err();
        assert_eq!(err.error.kind(), io::ErrorKind::Unsupported);
        assert!(!f.p("www.zip").exists());
    }

    #[test]
    fn only_independent_copies_run_together() {
        let copy = |from: &str, to: &str| Op::Copy {
            from: from.into(),
            to: to.into(),
        };
        let end = |ops: &[Op]| group_end(ops, 0);
        assert_eq!(end(&[copy("s/a", "d/a"), copy("t/b", "d/b")]), 2);
        assert_eq!(end(&[copy("s/a", "d/a"), copy("s/a", "e/a")]), 1);
        // The second needs the first.
        assert_eq!(end(&[copy("s/a", "d/a"), copy("d/a", "d/b")]), 1);
        assert_eq!(end(&[copy("s/a", "d/a"), copy("d/a/x", "d/x")]), 1);
        assert_eq!(end(&[copy("s/a", "d/a"), copy("d", "d/b")]), 1);
        assert_eq!(end(&[copy("s/a", "d/a"), copy("s/b", "d/a")]), 1);
    }

    /// The state after a crash in the middle of copying two items over an
    /// existing `todo.txt`; the first is cut off, the second not started.
    fn crash(f: &Fixture) -> (Vec<Op>, Interrupted) {
        fs::write(f.p("archive/todo.txt"), "old").unwrap();
        let sources = [f.p("projects/todo.txt"), f.p("projects/voice-lab")];
        let ops = plan_transfer_with(&sources, &f.p("archive"), true, |_| OnClash::Overwrite);
        let dir = f.p("journal");
        let mut journal = Journal::create(&dir, &ops).unwrap().unwrap();
        f.run(&ops[..2]).unwrap();
        journal.done(1);
        journal.done(2);
        journal.start(2, 4);
        fs::write(f.p("archive/todo.txt"), "to").unwrap();
        drop(journal);
        let job = crate::journal::find_interrupted(&dir).pop().unwrap();
        (ops, job)
    }

    #[test]
    fn an_interrupted_copy_resumes_and_can_still_be_undone() {
        let f = Fixture::new();
        let (ops, job) = crash(&f);
        let control = Control::default();
        Runner::new(&f.trash, &control).resume(job).unwrap();
        let text = |p: &str| fs::read_to_string(f.p(p)).unwrap();
        assert_eq!(text("archive/todo.txt"), "todo");
        assert_eq!(text("archive/voice-lab/notes.md"), "hi");
        assert_eq!(fs::read_dir(f.p("journal")).unwrap().count(), 0);
        // The cut-off file took the slot in the test trash.
        fs::remove_dir_all(f.trash.slot(&f.p("archive/todo.txt")))
            .or_else(|_| fs::remove_file(f.trash.slot(&f.p("archive/todo.txt"))))
            .unwrap();
        f.undo(&ops).unwrap();
        assert_eq!(text("archive/todo.txt"), "old");
        assert!(!f.p("archive/voice-lab").exists());
    }

    #[test]
    fn an_interrupted_copy_rolls_back() {
        let f = Fixture::new();
        let (_, job) = crash(&f);
        let control = Control::default();
        Runner::new(&f.trash, &control).roll_back(job).unwrap();
        assert_eq!(fs::read_to_string(f.p("archive/todo.txt")).unwrap(), "old");
        assert!(!f.p("archive/voice-lab").exists());
        assert!(f.p("projects/todo.txt").exists());
        assert_eq!(fs::read_dir(f.p("journal")).unwrap().count(), 0);
    }

    #[test]
    fn a_move_interrupted_while_trashing_rolls_back_or_finishes() {
        for resume in [true, false] {
            let f = Fixture::new();
            let ops = move_both(&f);
            let dir = f.p("journal");
            let mut journal = Journal::create(&dir, &ops).unwrap().unwrap();
            journal.start(0, 2);
            let copies: Vec<Op> = pairs(&ops)
                .into_iter()
                .map(|(from, to)| Op::Copy { from, to })
                .collect();
            f.run(&copies).unwrap();
            journal.copied(0, 2);
            f.trash.trash(&f.p("projects/todo.txt")).unwrap();
            drop(journal);
            let job = crate::journal::find_interrupted(&dir).pop().unwrap();
            let control = Control::default();
            let runner = Runner::new(&f.trash, &control);
            if resume {
                runner.resume(job).unwrap();
            } else {
                runner.roll_back(job).unwrap();
            }
            for name in ["todo.txt", "voice-lab"] {
                assert_eq!(f.p("archive").join(name).exists(), resume);
                assert_eq!(f.p("projects").join(name).exists(), !resume);
            }
        }
    }

    #[test]
    fn zip_and_undo() {
        let f = Fixture::new();
        let dest = f.p("archive/bundle.zip");
        let ops = [Op::Zip {
            sources: vec![f.p("projects/voice-lab"), f.p("projects/todo.txt")],
            dest: dest.clone(),
        }];
        f.run(&ops).unwrap();
        let mut archive = zip::ZipArchive::new(fs::File::open(&dest).unwrap()).unwrap();
        let mut names: Vec<String> = (0..archive.len())
            .map(|i| archive.by_index(i).unwrap().name().unwrap().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["todo.txt", "voice-lab/", "voice-lab/notes.md"]);
        f.undo(&ops).unwrap();
        assert!(!dest.exists());
    }

    #[test]
    fn unique_destinations() {
        let dir = Path::new("d");
        let taken = ["d/a.txt", "d/a (copy).txt", "d/.env"].map(PathBuf::from);
        let exists = |p: &Path| taken.iter().any(|t| t == p);
        assert_eq!(unique_destination(dir, "b.txt", exists), dir.join("b.txt"));
        assert_eq!(
            unique_destination(dir, "a.txt", exists),
            dir.join("a (copy 2).txt")
        );
        assert_eq!(
            unique_destination(dir, ".env", exists),
            dir.join(".env (copy)")
        );
        assert_eq!(split_ext("x.tar.gz"), ("x.tar", ".gz"));
    }

    #[test]
    fn transfer_clashes_overwrite_skip_or_keep_both() {
        let f = Fixture::new();
        fs::write(f.p("archive/todo.txt"), "old").unwrap();
        let sources = [f.p("projects/todo.txt"), f.p("projects/voice-lab")];
        assert_eq!(
            transfer_clashes(&sources, &f.p("archive"), true),
            ["todo.txt"]
        );
        assert!(transfer_clashes(&[f.p("projects/todo.txt")], &f.p("projects"), true).is_empty());
        let skip = plan_transfer_with(&sources, &f.p("archive"), true, |_| OnClash::Skip);
        assert_eq!(skip.len(), 1);
        let over = plan_transfer_with(&sources, &f.p("archive"), true, |_| OnClash::Overwrite);
        assert_eq!(over.len(), 4);
        assert!(is_bookkeeping(&over[0]) && is_bookkeeping(&over[1]));
        assert_eq!(describe_batch(&over), "Copied 2 items to archive");
        execute(&over, &f.trash).unwrap();
        assert_ne!(fs::read_to_string(f.p("archive/todo.txt")).unwrap(), "old");
        let undo: Vec<Op> = over.iter().rev().map(Op::inverse).collect();
        execute(&undo, &f.trash).unwrap();
        assert_eq!(fs::read_to_string(f.p("archive/todo.txt")).unwrap(), "old");
    }

    #[test]
    fn transfer_plans_skip_no_ops_and_rename_clashes() {
        let f = Fixture::new();
        fs::write(f.p("archive/todo.txt"), "other").unwrap();
        let sources = [f.p("projects/todo.txt"), f.p("projects/voice-lab")];
        let ops = plan_transfer(&sources, &f.p("archive"), false);
        assert_eq!(
            ops[0],
            Op::Move {
                from: sources[0].clone(),
                to: f.p("archive/todo (copy).txt")
            }
        );
        assert_eq!(ops.len(), 2);
        // Moving into the same folder or into itself does nothing.
        assert!(plan_transfer(&sources, &f.p("projects"), false).is_empty());
        assert!(plan_transfer(&[f.p("projects")], &f.p("projects/voice-lab"), false).is_empty());
        // Copying into the same folder makes a copy.
        let copy = plan_transfer(&[f.p("projects/todo.txt")], &f.p("projects"), true);
        assert_eq!(
            copy[0],
            Op::Copy {
                from: f.p("projects/todo.txt"),
                to: f.p("projects/todo (copy).txt")
            }
        );
    }

    #[test]
    fn batch_descriptions() {
        let p = |s: &str| PathBuf::from("root").join(s);
        let moves = [
            Op::Move {
                from: p("a/x"),
                to: p("b/x"),
            },
            Op::Move {
                from: p("a/y"),
                to: p("b/y"),
            },
        ];
        assert_eq!(describe_batch(&moves), "Moved 2 items to b");
        let renames = [
            Op::Move {
                from: p("a/x"),
                to: p("a/x2"),
            },
            Op::Move {
                from: p("a/y"),
                to: p("a/y2"),
            },
        ];
        assert_eq!(describe_batch(&renames), "Renamed 2 items");
        let trash = [Op::Trash { path: p("a/x") }, Op::Trash { path: p("a/y") }];
        assert_eq!(describe_batch(&trash), "Moved 2 items to the trash");
        assert_eq!(describe_batch(&trash[..1]), "Moved x to the trash");
    }
}
