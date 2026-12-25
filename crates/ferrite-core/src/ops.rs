//! File operations. Every [`Op`] has an inverse, so any batch can be undone
//! and redone. Deleting always goes to the system trash, never permanently.
//!
//! A batch runs as a transaction: if one step fails, the steps already done
//! are rolled back (in reverse) before the error is reported.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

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
    execute_with(ops, trash, |_| {})
}

/// [`execute`], calling `step` with the number of ops done after each one
/// (for a progress display).
pub fn execute_with(
    ops: &[Op],
    trash: &dyn TrashBackend,
    mut step: impl FnMut(usize),
) -> Result<(), OpError> {
    for (i, op) in ops.iter().enumerate() {
        let result = run(op, trash);
        step(i + 1);
        if let Err(error) = result {
            let rollback_error = ops[..i]
                .iter()
                .rev()
                .find_map(|done| run(&done.inverse(), trash).err());
            return Err(OpError {
                op: op.clone(),
                error,
                rollback_error,
            });
        }
    }
    Ok(())
}

fn ensure_free(path: &Path) -> io::Result<()> {
    if path.symlink_metadata().is_ok() {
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

fn run(op: &Op, trash: &dyn TrashBackend) -> io::Result<()> {
    match op {
        Op::Copy { from, to } => {
            ensure_free(to)?;
            copy_recursive(from, to)
        }
        Op::Move { from, to } => {
            // On case-insensitive systems `to` "exists" when only the case
            // changes (a.txt -> A.txt): that is the file itself.
            if !only_case_differs(from, to) {
                ensure_free(to)?;
            }
            match fs::rename(from, to) {
                Ok(()) => Ok(()),
                // Different volume: copy, then send the original to the trash.
                Err(_) if from.exists() && to.parent().is_some_and(Path::exists) => {
                    copy_recursive(from, to)?;
                    trash.trash(from)
                }
                Err(e) => Err(e),
            }
        }
        Op::Trash { path } => trash.trash(path),
        Op::Restore { path } => trash.restore(path),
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

fn copy_recursive(from: &Path, to: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(from)?;
    if meta.is_dir() {
        fs::create_dir(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy_recursive(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        fs::copy(from, to).map(|_| ())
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
        if to != *from && to.symlink_metadata().is_ok() && !names.contains(&name) {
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
        let taken = |p: &Path| p.symlink_metadata().is_ok() || planned.iter().any(|q| q == p);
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
        if from.symlink_metadata().is_err()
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
