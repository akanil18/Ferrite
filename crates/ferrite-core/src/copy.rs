//! The copy engine: copies files and folders with progress, pause, cancel
//! and an optional check of what was written.
//!
//! Everything to copy is listed first (so the totals are known), then files
//! are copied by a few threads at once, or by one thread when a spinning
//! disk is involved. Nothing is ever overwritten. A copy that fails or is
//! cancelled removes what it created; one interrupted by a crash can go on
//! where it stopped ([`Mode::Resume`], see [`crate::journal`]).

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Instant;

/// Most files copied at once.
const MAX_THREADS: usize = 8;
/// Bytes compared at a time when checking a copy.
const CHECK_CHUNK: usize = 1 << 20;
/// Milliseconds between two wake-ups of the progress display.
const WAKE_EVERY: u64 = 100;

type Waker = Arc<dyn Fn() + Send + Sync>;

/// Shared between a running job and whoever watches it: progress one way,
/// pause and cancel the other. Clones share the same state.
#[derive(Clone)]
pub struct Control(Arc<Shared>);

struct Shared {
    cancelled: AtomicBool,
    paused: Mutex<bool>,
    resumed: Condvar,
    steps: AtomicUsize,
    total_steps: AtomicUsize,
    files: AtomicU64,
    total_files: AtomicU64,
    bytes: AtomicU64,
    total_bytes: AtomicU64,
    waker: Option<Waker>,
    started: Instant,
    last_wake: AtomicU64,
}

impl std::fmt::Debug for Control {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Control")
            .field("progress", &self.progress())
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

/// How far a job is. Totals grow as the job finds out what there is to do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    /// Operations of the batch.
    pub steps: usize,
    pub total_steps: usize,
    pub files: u64,
    pub total_files: u64,
    pub bytes: u64,
    pub total_bytes: u64,
    pub paused: bool,
}

impl Default for Control {
    fn default() -> Self {
        Self::build(None)
    }
}

impl Control {
    /// A control that calls `waker` a few times a second while it progresses.
    pub fn with_waker(waker: Waker) -> Self {
        Self::build(Some(waker))
    }

    fn build(waker: Option<Waker>) -> Self {
        Self(Arc::new(Shared {
            cancelled: AtomicBool::new(false),
            paused: Mutex::new(false),
            resumed: Condvar::new(),
            steps: AtomicUsize::new(0),
            total_steps: AtomicUsize::new(0),
            files: AtomicU64::new(0),
            total_files: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            total_bytes: AtomicU64::new(0),
            waker,
            started: Instant::now(),
            last_wake: AtomicU64::new(0),
        }))
    }

    /// Stops the job at the next chance, also when it is paused.
    pub fn cancel(&self) {
        self.0.cancelled.store(true, Relaxed);
        // Taking the lock makes sure a thread about to wait sees the flag.
        drop(self.0.paused.lock().unwrap_or_else(PoisonError::into_inner));
        self.0.resumed.notify_all();
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Relaxed)
    }

    pub fn set_paused(&self, paused: bool) {
        *self.0.paused.lock().unwrap_or_else(PoisonError::into_inner) = paused;
        self.0.resumed.notify_all();
    }

    pub fn is_paused(&self) -> bool {
        *self.0.paused.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn progress(&self) -> Progress {
        let s = &self.0;
        Progress {
            steps: s.steps.load(Relaxed),
            total_steps: s.total_steps.load(Relaxed),
            files: s.files.load(Relaxed),
            total_files: s.total_files.load(Relaxed),
            bytes: s.bytes.load(Relaxed),
            total_bytes: s.total_bytes.load(Relaxed),
            paused: self.is_paused(),
        }
    }

    pub(crate) fn set_steps(&self, done: usize, total: usize) {
        self.0.steps.store(done, Relaxed);
        self.0.total_steps.store(total, Relaxed);
        self.wake();
    }

    /// Waits while the job is paused; an error once it is cancelled.
    pub(crate) fn checkpoint(&self) -> io::Result<()> {
        let mut paused = self.0.paused.lock().unwrap_or_else(PoisonError::into_inner);
        while *paused && !self.is_cancelled() {
            paused = self
                .0
                .resumed
                .wait(paused)
                .unwrap_or_else(PoisonError::into_inner);
        }
        if self.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        Ok(())
    }

    pub(crate) fn add_totals(&self, files: u64, bytes: u64) {
        self.0.total_files.fetch_add(files, Relaxed);
        self.0.total_bytes.fetch_add(bytes, Relaxed);
    }

    pub(crate) fn file_done(&self) {
        self.0.files.fetch_add(1, Relaxed);
        self.wake();
    }

    pub(crate) fn add_bytes(&self, n: u64) {
        self.0.bytes.fetch_add(n, Relaxed);
        self.wake();
    }

    fn wake(&self) {
        let Some(waker) = &self.0.waker else { return };
        let now = self.0.started.elapsed().as_millis() as u64;
        let last = self.0.last_wake.load(Relaxed);
        let due = now >= last + WAKE_EVERY;
        // One thread wins the exchange and does the waking.
        if due
            && self
                .0
                .last_wake
                .compare_exchange(last, now, Relaxed, Relaxed)
                .is_ok()
        {
            waker();
        }
    }
}

/// What to do about destinations that are already there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// They are an error, and a failed copy leaves nothing behind.
    Fresh,
    /// Go on with a copy a crash interrupted: finished files are kept (after
    /// comparing them with the original), others are handed to the caller's
    /// trash and copied again. A failure leaves everything in place, so the
    /// copy can be resumed once more.
    Resume,
}

/// The file a copy failed on. It is the inner error of the [`io::Error`]
/// (`error.get_ref()`), which has the same kind.
#[derive(Debug)]
pub struct FileError {
    pub path: PathBuf,
    pub source: io::Error,
}

impl std::fmt::Display for FileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.source)
    }
}

impl std::error::Error for FileError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

fn at_file(path: &Path, source: io::Error) -> io::Error {
    // Cancelling is not about any one file.
    if source.kind() == io::ErrorKind::Interrupted {
        return source;
    }
    let path = path.to_path_buf();
    io::Error::new(source.kind(), FileError { path, source })
}

/// A copy failed: which of the pairs, and why.
#[derive(Debug)]
pub struct CopyError {
    pub pair: usize,
    pub error: io::Error,
}

struct Item {
    /// Index of the pair it belongs to.
    pair: usize,
    from: PathBuf,
    to: PathBuf,
    len: u64,
    link: bool,
}

#[derive(Default)]
struct Plan {
    /// Folders to create, parents first: `(pair, from, to)`.
    dirs: Vec<(usize, PathBuf, PathBuf)>,
    files: Vec<Item>,
}

/// Copies every `(from, to)` pair, folders with all they contain. `discard`
/// gets rid of an unfinished file when resuming (it goes to the trash).
pub fn copy_all(
    pairs: &[(PathBuf, PathBuf)],
    mode: Mode,
    verify: bool,
    control: &Control,
    discard: &(dyn Fn(&Path) -> io::Result<()> + Sync),
) -> Result<(), CopyError> {
    let mut plan = Plan::default();
    for (pair, (from, to)) in pairs.iter().enumerate() {
        list(pair, from, to, &mut plan, control).map_err(|error| CopyError { pair, error })?;
    }
    let bytes = plan.files.iter().map(|f| f.len).sum();
    control.add_totals(plan.files.len() as u64, bytes);

    let mut created = Created::default();
    let result = make_dirs(&plan, mode, control, &mut created).and_then(|()| {
        let job = Job {
            plan: &plan,
            mode,
            verify,
            control,
            discard,
            next: AtomicUsize::new(0),
            failed: Mutex::new(None),
            done: Mutex::new(Vec::new()),
        };
        let result = job.run(threads_for(pairs, plan.files.len()));
        created.files = job
            .done
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
        result
    });
    if result.is_err() {
        if mode == Mode::Fresh {
            created.remove(&plan);
        }
        return result;
    }
    // Children first: writing into a folder changes its time.
    for (_, from, to) in plan.dirs.iter().rev() {
        copy_dir_attributes(from, to);
    }
    Ok(())
}

/// Several files at a time, except when a disk would have to seek.
fn threads_for(pairs: &[(PathBuf, PathBuf)], files: usize) -> usize {
    if files < 2 {
        return 1;
    }
    let seeks = pairs.first().is_some_and(|(from, to)| {
        [from, to]
            .iter()
            .filter_map(|p| p.parent())
            .any(crate::priority::has_seek_penalty)
    });
    if seeks {
        return 1;
    }
    std::thread::available_parallelism()
        .map_or(2, |n| n.get())
        .clamp(2, MAX_THREADS)
        .min(files)
}

/// Lists what is under `from` (which may be a file) into `plan`.
fn list(pair: usize, from: &Path, to: &Path, plan: &mut Plan, control: &Control) -> io::Result<()> {
    let meta = fs::symlink_metadata(from).map_err(|e| at_file(from, e))?;
    let mut stack = vec![(from.to_path_buf(), to.to_path_buf(), meta)];
    while let Some((from, to, meta)) = stack.pop() {
        if !meta.is_dir() {
            plan.files.push(item(pair, from, to, &meta)?);
            continue;
        }
        control.checkpoint()?;
        for entry in fs::read_dir(&from).map_err(|e| at_file(&from, e))? {
            let entry = entry.map_err(|e| at_file(&from, e))?;
            let path = entry.path();
            let meta = entry.metadata().map_err(|e| at_file(&path, e))?;
            stack.push((path, to.join(entry.file_name()), meta));
        }
        plan.dirs.push((pair, from, to));
    }
    Ok(())
}

fn item(pair: usize, from: PathBuf, to: PathBuf, meta: &fs::Metadata) -> io::Result<Item> {
    let mut len = meta.len();
    let mut link = meta.is_symlink();
    // On Windows, links to files are copied as the file they point to
    // (creating links needs a special right there).
    if link
        && cfg!(windows)
        && let Ok(target) = fs::metadata(&from)
        && target.is_file()
    {
        len = target.len();
        link = false;
    } else if link {
        len = 0;
    } else if !meta.is_file() {
        let error = io::Error::new(io::ErrorKind::InvalidInput, "not a regular file");
        return Err(at_file(&from, error));
    }
    Ok(Item {
        pair,
        from,
        to,
        len,
        link,
    })
}

/// What a copy has made so far, to remove it if the copy fails.
#[derive(Default)]
struct Created {
    /// The first `dirs` folders of the plan.
    dirs: usize,
    /// Indexes of finished files.
    files: Vec<usize>,
}

impl Created {
    /// Removes exactly the files this copy created and its folders if they
    /// are empty then. The originals are untouched, so nothing is lost.
    fn remove(&self, plan: &Plan) {
        for &i in &self.files {
            remove_own_file(&plan.files[i].to);
        }
        for (_, _, dir) in plan.dirs[..self.dirs].iter().rev() {
            if let Err(err) = fs::remove_dir(dir) {
                log::warn!("could not remove {}: {err}", dir.display());
            }
        }
    }
}

fn remove_own_file(path: &Path) {
    #[cfg(windows)]
    sys::clear_attributes(path);
    // On Windows a link to a folder is removed like a folder.
    let result = fs::remove_file(path).or_else(|e| fs::remove_dir(path).map_err(|_| e));
    if let Err(err) = result {
        log::warn!("could not remove {}: {err}", path.display());
    }
}

fn make_dirs(
    plan: &Plan,
    mode: Mode,
    control: &Control,
    created: &mut Created,
) -> Result<(), CopyError> {
    for (pair, _, to) in &plan.dirs {
        let made = control
            .checkpoint()
            .and_then(|()| match fs::create_dir(to) {
                Err(_) if mode == Mode::Resume && to.is_dir() => Ok(()),
                result => result.map_err(|e| at_file(to, e)),
            });
        made.map_err(|error| CopyError { pair: *pair, error })?;
        created.dirs += 1;
    }
    Ok(())
}

struct Job<'a> {
    plan: &'a Plan,
    mode: Mode,
    verify: bool,
    control: &'a Control,
    discard: &'a (dyn Fn(&Path) -> io::Result<()> + Sync),
    next: AtomicUsize,
    failed: Mutex<Option<CopyError>>,
    done: Mutex<Vec<usize>>,
}

impl Job<'_> {
    fn run(&self, threads: usize) -> Result<(), CopyError> {
        std::thread::scope(|scope| {
            for _ in 1..threads {
                scope.spawn(|| self.work());
            }
            self.work();
        });
        let mut failed = self.failed.lock().unwrap_or_else(PoisonError::into_inner);
        failed.take().map_or(Ok(()), Err)
    }

    fn work(&self) {
        let mut done = Vec::new();
        while !self.has_failed() {
            let i = self.next.fetch_add(1, Relaxed);
            let Some(item) = self.plan.files.get(i) else {
                break;
            };
            match self.copy_item(item) {
                Ok(()) => {
                    done.push(i);
                    self.control.file_done();
                }
                Err(error) => {
                    let mut failed = self.failed.lock().unwrap_or_else(PoisonError::into_inner);
                    failed.get_or_insert(CopyError {
                        pair: item.pair,
                        error,
                    });
                }
            }
        }
        self.done
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .append(&mut done);
    }

    fn has_failed(&self) -> bool {
        self.failed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    fn copy_item(&self, item: &Item) -> io::Result<()> {
        let Item { from, to, .. } = item;
        self.control.checkpoint()?;
        if self.mode == Mode::Resume && to.symlink_metadata().is_ok() {
            if self.is_finished(item)? {
                self.control.add_bytes(item.len);
                return Ok(());
            }
            (self.discard)(to).map_err(|e| at_file(to, e))?;
        }
        if item.link {
            return copy_link(from, to).map_err(|e| at_file(from, e));
        }
        sys::copy_file(from, to, self.control).map_err(|e| at_file(from, e))?;
        if self.verify {
            let checked = same_contents(from, to, self.control).and_then(|same| {
                same.then_some(()).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "the copy is not the same as the original",
                    )
                })
            });
            if let Err(err) = checked {
                remove_own_file(to);
                return Err(at_file(from, err));
            }
        }
        Ok(())
    }

    /// True if an earlier run already copied `item` completely. Contents are
    /// compared: after a power cut a file can have its full size and time
    /// but not its data.
    fn is_finished(&self, item: &Item) -> io::Result<bool> {
        if item.link {
            return Ok(match (fs::read_link(&item.from), fs::read_link(&item.to)) {
                (Ok(a), Ok(b)) => a == b,
                _ => false,
            });
        }
        let meta = item.to.symlink_metadata()?;
        if !meta.is_file() || meta.len() != item.len {
            return Ok(false);
        }
        same_contents(&item.from, &item.to, self.control).map_err(|e| at_file(&item.to, e))
    }
}

/// Compares two files byte by byte, reading `copy` from the disk itself
/// rather than from the system's cache where that is possible.
fn same_contents(original: &Path, copy: &Path, control: &Control) -> io::Result<bool> {
    let mut a = fs::File::open(original)?;
    let mut b = sys::open_uncached(copy)?;
    let mut buf_a = vec![0; CHECK_CHUNK];
    // Uncached reads need a buffer aligned to the disk's sectors.
    const ALIGN: usize = 4096;
    let mut buf_b = vec![0; CHECK_CHUNK + ALIGN];
    let offset = buf_b.as_ptr().align_offset(ALIGN).min(ALIGN);
    let buf_b = &mut buf_b[offset..offset + CHECK_CHUNK];
    loop {
        control.checkpoint()?;
        let n = b.read(buf_b)?;
        if n == 0 {
            return Ok(a.read(&mut buf_a[..1])? == 0);
        }
        match a.read_exact(&mut buf_a[..n]) {
            Ok(()) if buf_a[..n] == buf_b[..n] => {}
            Ok(()) => return Ok(false),
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
            Err(e) => return Err(e),
        }
    }
}

#[cfg(unix)]
fn copy_link(from: &Path, to: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(fs::read_link(from)?, to)
}

#[cfg(windows)]
fn copy_link(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::fs::{symlink_dir, symlink_file};
    let target = fs::read_link(from)?;
    if from.is_dir() {
        symlink_dir(target, to)
    } else {
        symlink_file(target, to)
    }
}

#[cfg(not(any(unix, windows)))]
fn copy_link(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::other("links are not supported here"))
}

/// Gives the folder `to` the times and attributes of `from`. Best effort:
/// the files are there, so this never fails a copy.
fn copy_dir_attributes(from: &Path, to: &Path) {
    let result = fs::metadata(from).and_then(|meta| sys::set_dir_attributes(to, &meta));
    if let Err(err) = result {
        log::debug!("could not set the attributes of {}: {err}", to.display());
    }
}

#[cfg(windows)]
mod sys {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::{
        COPY_FILE_FAIL_IF_EXISTS, CopyFileExW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL,
        FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_NO_BUFFERING, FILE_WRITE_ATTRIBUTES,
        LPPROGRESS_ROUTINE_CALLBACK_REASON, SetFileAttributesW,
    };

    const PROGRESS_CONTINUE: u32 = 0;
    const PROGRESS_CANCEL: u32 = 1;

    /// NUL-terminated, with the `\\?\` prefix long paths need.
    fn wide(path: &Path) -> Vec<u16> {
        let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        let raw: Vec<u16> = absolute.as_os_str().encode_wide().collect();
        let units = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        let mut out = if raw.len() < 240 || raw.starts_with(&units(r"\\?\")) {
            raw
        } else if let Some(share) = raw.strip_prefix(units(r"\\").as_slice()) {
            [&units(r"\\?\UNC\"), share].concat()
        } else {
            [units(r"\\?\"), raw].concat()
        };
        out.push(0);
        out
    }

    struct Watch<'a> {
        control: &'a Control,
        /// Bytes of this file counted so far.
        counted: u64,
        /// The destination was created by this copy.
        created: bool,
    }

    unsafe extern "system" fn on_progress(
        _size: i64,
        transferred: i64,
        _stream_size: i64,
        _stream_transferred: i64,
        _stream: u32,
        _reason: LPPROGRESS_ROUTINE_CALLBACK_REASON,
        _source: HANDLE,
        _dest: HANDLE,
        data: *const c_void,
    ) -> u32 {
        // SAFETY: `data` is the `Watch` passed to CopyFileExW, which calls
        // this on its own thread while the caller waits.
        let watch = unsafe { &mut *data.cast_mut().cast::<Watch<'_>>() };
        watch.created = true;
        let transferred = transferred.max(0) as u64;
        watch
            .control
            .add_bytes(transferred.saturating_sub(watch.counted));
        watch.counted = watch.counted.max(transferred);
        if watch.control.checkpoint().is_err() {
            PROGRESS_CANCEL
        } else {
            PROGRESS_CONTINUE
        }
    }

    /// Copies data, alternate streams, attributes and times.
    pub fn copy_file(from: &Path, to: &Path, control: &Control) -> io::Result<()> {
        let (wide_from, wide_to) = (wide(from), wide(to));
        let mut watch = Watch {
            control,
            counted: 0,
            created: false,
        };
        // SAFETY: both paths are NUL-terminated and `watch` outlives the call.
        let ok = unsafe {
            CopyFileExW(
                wide_from.as_ptr(),
                wide_to.as_ptr(),
                Some(on_progress),
                (&raw mut watch).cast(),
                std::ptr::null_mut(),
                COPY_FILE_FAIL_IF_EXISTS,
            )
        };
        if ok != 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        // Windows removes an unfinished copy itself; make sure of it.
        if watch.created && to.symlink_metadata().is_ok() {
            remove_own_file(to);
        }
        control.checkpoint()?;
        Err(error)
    }

    pub fn open_uncached(path: &Path) -> io::Result<fs::File> {
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_NO_BUFFERING)
            .open(path)
            // Some network drives don't offer it.
            .or_else(|_| fs::File::open(path))
    }

    pub fn clear_attributes(path: &Path) {
        // SAFETY: the path is NUL-terminated.
        unsafe { SetFileAttributesW(wide(path).as_ptr(), FILE_ATTRIBUTE_NORMAL) };
    }

    pub fn set_dir_attributes(dir: &Path, like: &fs::Metadata) -> io::Result<()> {
        fs::OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(dir)?
            .set_times(fs::FileTimes::new().set_modified(like.modified()?))?;
        let kept = like.file_attributes()
            & (FILE_ATTRIBUTE_READONLY
                | FILE_ATTRIBUTE_HIDDEN
                | FILE_ATTRIBUTE_SYSTEM
                | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED);
        // SAFETY: the path is NUL-terminated.
        if kept != 0 && unsafe { SetFileAttributesW(wide(dir).as_ptr(), kept) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod sys {
    use super::*;

    /// Copies data, permissions and times; on file systems that can, the
    /// copy shares its blocks with the original.
    pub fn copy_file(from: &Path, to: &Path, control: &Control) -> io::Result<()> {
        let source = fs::File::open(from)?;
        let meta = source.metadata()?;
        write_copy(from, &source, to, control)?;
        let finish = || {
            fs::set_permissions(to, meta.permissions())?;
            let times = fs::FileTimes::new()
                .set_modified(meta.modified()?)
                .set_accessed(meta.accessed()?);
            // Not every file system keeps times.
            let _ = fs::File::open(to).and_then(|f| f.set_times(times));
            Ok(())
        };
        finish().inspect_err(|_| remove_own_file(to))
    }

    /// macOS: `fs::copy` clones the file on APFS, which is instant.
    #[cfg(target_os = "macos")]
    fn write_copy(from: &Path, _: &fs::File, to: &Path, control: &Control) -> io::Result<()> {
        if to.symlink_metadata().is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let copied = fs::copy(from, to).inspect_err(|_| remove_own_file(to))?;
        control.add_bytes(copied);
        Ok(())
    }

    /// `io::copy` uses `copy_file_range` between files on Linux. Going in
    /// pieces lets the copy report, pause and stop.
    #[cfg(not(target_os = "macos"))]
    fn write_copy(_: &Path, source: &fs::File, to: &Path, control: &Control) -> io::Result<()> {
        const PIECE: u64 = 64 << 20;
        let dest = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(to)?;
        let write = || {
            loop {
                control.checkpoint()?;
                let copied = io::copy(&mut source.take(PIECE), &mut &dest)?;
                if copied == 0 {
                    return Ok(());
                }
                control.add_bytes(copied);
            }
        };
        write().inspect_err(|_| remove_own_file(to))
    }

    pub fn open_uncached(path: &Path) -> io::Result<fs::File> {
        fs::File::open(path)
    }

    pub fn set_dir_attributes(dir: &Path, like: &fs::Metadata) -> io::Result<()> {
        let times = fs::FileTimes::new().set_modified(like.modified()?);
        let _ = fs::File::open(dir).and_then(|f| f.set_times(times));
        fs::set_permissions(dir, like.permissions())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    fn no_discard(path: &Path) -> io::Result<()> {
        panic!("nothing to discard, got {}", path.display())
    }

    fn copy(from: &Path, to: &Path, control: &Control) -> Result<(), CopyError> {
        let pairs = [(from.to_path_buf(), to.to_path_buf())];
        copy_all(&pairs, Mode::Fresh, true, control, &no_discard)
    }

    /// `src` with 40 small files in two folders and an empty folder.
    fn tree(root: &Path) -> PathBuf {
        let src = root.join("src");
        fs::create_dir_all(src.join("sub/empty")).unwrap();
        for i in 0..40 {
            let dir = if i % 2 == 0 { "" } else { "sub" };
            let path = src.join(dir).join(format!("f{i}.txt"));
            fs::write(path, format!("file {i}")).unwrap();
        }
        src
    }

    #[test]
    fn copies_a_tree_with_times_and_progress() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tree(tmp.path());
        let old = SystemTime::now() - Duration::from_secs(100_000);
        let file = fs::OpenOptions::new()
            .write(true)
            .open(src.join("f0.txt"))
            .unwrap();
        file.set_times(fs::FileTimes::new().set_modified(old))
            .unwrap();
        drop(file);
        let dest = tmp.path().join("dest");
        let control = Control::default();
        copy(&src, &dest, &control).unwrap();
        assert_eq!(fs::read(dest.join("sub/f39.txt")).unwrap(), b"file 39");
        assert!(dest.join("sub/empty").is_dir());
        let modified = |p: PathBuf| fs::metadata(p).unwrap().modified().unwrap();
        assert_eq!(modified(dest.join("f0.txt")), modified(src.join("f0.txt")));
        assert_eq!(modified(dest.join("sub")), modified(src.join("sub")));
        let p = control.progress();
        assert_eq!((p.files, p.total_files), (40, 40));
        assert_eq!(p.bytes, p.total_bytes);
        assert!(p.bytes > 0);
    }

    #[test]
    fn a_failure_removes_only_what_the_copy_made() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tree(tmp.path());
        let taken = tmp.path().join("taken.txt");
        fs::write(&taken, "mine").unwrap();
        let pairs = [
            (src.clone(), tmp.path().join("dest")),
            (src.join("f0.txt"), taken.clone()),
        ];
        let err =
            copy_all(&pairs, Mode::Fresh, false, &Control::default(), &no_discard).unwrap_err();
        assert_eq!(err.pair, 1);
        assert_eq!(err.error.kind(), io::ErrorKind::AlreadyExists);
        let inner = err.error.get_ref().unwrap().downcast_ref::<FileError>();
        assert_eq!(inner.unwrap().path, src.join("f0.txt"));
        assert_eq!(fs::read_to_string(&taken).unwrap(), "mine");
        assert!(!tmp.path().join("dest").exists());
        assert!(src.join("f0.txt").exists());
    }

    #[test]
    fn a_cancelled_copy_leaves_nothing_behind_even_when_paused() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tree(tmp.path());
        let dest = tmp.path().join("dest");
        let control = Control::default();
        control.set_paused(true);
        let watcher = control.clone();
        let job = std::thread::spawn({
            let dest = dest.clone();
            move || copy(&src, &dest, &control)
        });
        std::thread::sleep(Duration::from_millis(50));
        assert!(!job.is_finished(), "paused");
        watcher.cancel();
        let err = job.join().unwrap().unwrap_err();
        assert_eq!(err.error.kind(), io::ErrorKind::Interrupted);
        assert!(!dest.exists());
    }

    #[test]
    fn cancelling_in_the_middle_of_a_big_file_removes_it() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("big.bin");
        fs::File::create(&src).unwrap().set_len(256 << 20).unwrap();
        let dest = tmp.path().join("copy.bin");
        let slot: Arc<Mutex<Option<Control>>> = Arc::default();
        let seen = Arc::clone(&slot);
        // The first progress report cancels the copy.
        let control = Control::with_waker(Arc::new(move || {
            if let Some(c) = &*seen.lock().unwrap() {
                c.0.cancelled.store(true, Relaxed);
            }
        }));
        *slot.lock().unwrap() = Some(control.clone());
        std::thread::sleep(Duration::from_millis(WAKE_EVERY + 10));
        let err = copy(&src, &dest, &control).unwrap_err();
        assert_eq!(err.error.kind(), io::ErrorKind::Interrupted);
        assert!(!dest.exists());
        assert!(src.exists());
        slot.lock().unwrap().take();
    }

    #[test]
    fn resuming_keeps_good_files_and_redoes_the_others() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tree(tmp.path());
        let dest = tmp.path().join("dest");
        fs::create_dir(&dest).unwrap();
        fs::write(dest.join("f0.txt"), "file 0").unwrap(); // complete
        fs::write(dest.join("f2.txt"), "\0\0\0\0\0\0").unwrap(); // right size, no data
        fs::write(dest.join("f4.txt"), "fi").unwrap(); // cut off
        fs::write(dest.join("mine.txt"), "added by the user").unwrap();
        let discarded = Mutex::new(Vec::new());
        let discard = |p: &Path| {
            discarded.lock().unwrap().push(p.to_path_buf());
            fs::remove_file(p)
        };
        let pairs = [(src, dest.clone())];
        copy_all(&pairs, Mode::Resume, false, &Control::default(), &discard).unwrap();
        let mut discarded = discarded.into_inner().unwrap();
        discarded.sort();
        assert_eq!(discarded, [dest.join("f2.txt"), dest.join("f4.txt")]);
        for i in [0, 2, 4] {
            let text = fs::read_to_string(dest.join(format!("f{i}.txt"))).unwrap();
            assert_eq!(text, format!("file {i}"));
        }
        assert!(dest.join("sub/f1.txt").exists() && dest.join("mine.txt").exists());
    }

    #[test]
    fn comparing_finds_differences_in_bytes_and_length() {
        let tmp = tempfile::tempdir().unwrap();
        let p = |n: &str| tmp.path().join(n);
        let data = vec![7u8; CHECK_CHUNK + 123];
        fs::write(p("a"), &data).unwrap();
        fs::write(p("same"), &data).unwrap();
        fs::write(p("short"), &data[1..]).unwrap();
        let mut other = data.clone();
        *other.last_mut().unwrap() = 8;
        fs::write(p("other"), &other).unwrap();
        let same = |a: &str, b: &str| same_contents(&p(a), &p(b), &Control::default()).unwrap();
        assert!(same("a", "same"));
        assert!(!same("a", "short") && !same("short", "a") && !same("a", "other"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_keeps_streams_attributes_and_long_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        let mut deep = src.clone();
        for _ in 0..6 {
            deep = deep.join("d".repeat(50));
        }
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("deep.txt"), "deep").unwrap();
        fs::write(src.join("a.txt"), "main").unwrap();
        fs::write(src.join("a.txt:note"), "stream").unwrap();
        let mut perms = fs::metadata(src.join("a.txt")).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(src.join("a.txt"), perms).unwrap();
        let dest = tmp.path().join("dest");
        copy(&src, &dest, &Control::default()).unwrap();
        assert_eq!(fs::read(dest.join("a.txt:note")).unwrap(), b"stream");
        assert!(
            fs::metadata(dest.join("a.txt"))
                .unwrap()
                .permissions()
                .readonly()
        );
        let deep = dest.join(deep.strip_prefix(&src).unwrap()).join("deep.txt");
        assert_eq!(fs::read(deep).unwrap(), b"deep");
        // Read-only copies are cleaned up too.
        remove_own_file(&dest.join("a.txt"));
        assert!(!dest.join("a.txt").exists());
        sys::clear_attributes(&src.join("a.txt"));
    }

    #[cfg(unix)]
    #[test]
    fn unix_links_stay_links() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tree(tmp.path());
        std::os::unix::fs::symlink("f0.txt", src.join("link")).unwrap();
        std::os::unix::fs::symlink("nowhere", src.join("broken")).unwrap();
        let dest = tmp.path().join("dest");
        copy(&src, &dest, &Control::default()).unwrap();
        assert_eq!(
            fs::read_link(dest.join("link")).unwrap(),
            Path::new("f0.txt")
        );
        assert_eq!(
            fs::read_link(dest.join("broken")).unwrap(),
            Path::new("nowhere")
        );
    }
}
