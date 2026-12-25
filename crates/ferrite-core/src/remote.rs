//! Remote folders: paths like `sftp://me@host/srv/www` and
//! `s3://bucket/photos` work wherever a folder path does.
//!
//! This module knows the paths and what a remote file system must be able
//! to do ([`Backend`]); the `ferrite-remote` crate implements it for SFTP
//! and S3 and is plugged in with [`install`]. Without it, opening a remote
//! path says that this build can't.
//!
//! Everything here may talk to the network: call it on workers only (except
//! [`Location::parse`] and [`is_remote`], which only look at the text).
//!
//! Nothing is erased for good, as everywhere in Ferrite: deleting moves the
//! item to a `.ferrite-trash` folder on the server, which undo restores from.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::copy::Control;
use crate::entry::{Entry, EntryKind};
use crate::jobs::CancelToken;

pub const SCHEMES: [&str; 2] = ["sftp", "s3"];
const TRASH_DIR: &str = ".ferrite-trash";

/// A parsed remote path.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Location {
    /// `sftp` or `s3`.
    pub scheme: String,
    /// `user@host:port`, or the bucket.
    pub authority: String,
    /// From the root, with `/` between names and none at the end: `/srv/www`,
    /// or empty for the root itself.
    pub path: String,
}

impl Location {
    pub fn parse(path: &Path) -> Option<Self> {
        let text = path.to_str()?;
        let (scheme, rest) = text.split_once(':')?;
        if !SCHEMES.contains(&scheme) {
            return None;
        }
        let rest = if cfg!(windows) {
            rest.replace('\\', "/")
        } else {
            rest.to_owned()
        };
        let mut names = rest
            .strip_prefix('/')?
            .split('/')
            .filter(|n| !n.is_empty() && *n != ".");
        let authority = names.next()?.to_owned();
        let mut path = String::new();
        for name in names {
            if name == ".." {
                path.truncate(path.rfind('/').unwrap_or(0));
            } else {
                path.push('/');
                path.push_str(name);
            }
        }
        Some(Self {
            scheme: scheme.to_owned(),
            authority,
            path,
        })
    }

    /// The server or bucket: `sftp://me@host`.
    pub fn root(&self) -> String {
        format!("{}://{}", self.scheme, self.authority)
    }

    pub fn to_path(&self) -> PathBuf {
        PathBuf::from(format!("{}{}", self.root(), self.path))
    }

    fn same_server(&self, other: &Self) -> bool {
        self.scheme == other.scheme && self.authority == other.authority
    }
}

/// `path` as the user would type it: a remote one with `/` throughout.
pub fn display(path: &Path) -> String {
    match Location::parse(path) {
        Some(at) => format!("{}{}", at.root(), at.path),
        None => path.display().to_string(),
    }
}

/// Whether joining `name` to a folder leads to an item in that folder. The
/// server picks the names, so it could say `..` or, on Windows, `C:x`.
fn usable(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    let first = parts.next();
    matches!(first, Some(std::path::Component::Normal(n)) if n == name) && parts.next().is_none()
}

/// Whether `path` is remote, judged by its text.
pub fn is_remote(path: &Path) -> bool {
    Location::parse(path).is_some()
}

/// The top of a server or bucket, which has no parent folder.
pub fn is_root(path: &Path) -> bool {
    Location::parse(path).is_some_and(|l| l.path.is_empty())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stat {
    pub is_dir: bool,
    pub len: u64,
    pub modified: Option<SystemTime>,
}

/// Called with the bytes moved since the last call; an error stops the
/// transfer.
pub type OnBytes<'a> = &'a mut dyn FnMut(u64) -> io::Result<()>;

/// A connected remote file system. Paths are like [`Location::path`].
pub trait Backend: Send + Sync {
    fn list(&self, dir: &str, cancel: &CancelToken) -> io::Result<Vec<Entry>>;
    /// `None` if there is nothing at `path`.
    fn stat(&self, path: &str) -> io::Result<Option<Stat>>;
    /// Writes the file to `out`, at most `max` bytes of it if given.
    fn download(
        &self,
        path: &str,
        max: Option<u64>,
        out: &mut (dyn Write + Send),
        on_bytes: OnBytes,
    ) -> io::Result<()>;
    /// Creates a file with the `len` bytes of `data`. Fails with
    /// `AlreadyExists` instead of replacing one, and leaves nothing behind
    /// if it fails.
    fn upload(
        &self,
        path: &str,
        len: u64,
        data: &mut (dyn Read + Send),
        on_bytes: OnBytes,
    ) -> io::Result<()>;
    fn create_dir(&self, path: &str) -> io::Result<()>;
    /// Moves a file or folder. Fails if something is at `to`.
    fn rename(&self, from: &str, to: &str) -> io::Result<()>;
    fn remove_file(&self, path: &str) -> io::Result<()>;
    /// Removes a folder that is empty.
    fn remove_dir(&self, path: &str) -> io::Result<()>;
    /// The folder the trash is kept in, somewhere [`Backend::rename`] can
    /// reach.
    fn trash_parent(&self) -> io::Result<String>;
}

/// Something only the user can answer before a connection can be made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Question {
    /// Password of `sftp://user@host`. `rejected`: the last one was wrong.
    Password { server: String, rejected: bool },
    /// First contact with an SSH server: is this its key?
    TrustHost { server: String, fingerprint: String },
    /// Access key ID and secret key for a bucket, separated by a space.
    AccessKeys { server: String, rejected: bool },
}

impl Question {
    pub fn server(&self) -> &str {
        match self {
            Self::Password { server, .. }
            | Self::TrustHost { server, .. }
            | Self::AccessKeys { server, .. } => server,
        }
    }
}

/// Makes connections. Implementations keep them open and shared.
pub trait Connector: Send + Sync {
    fn connect(&self, at: &Location) -> io::Result<Arc<dyn Backend>>;
    /// The next thing to ask the user, set when a connection failed for
    /// want of it. Never blocks: the UI polls it.
    fn question(&self) -> Option<Question>;
    /// Drops waiting questions about the server of `question`: the user is
    /// already looking at one.
    fn forget(&self, _: &Question) {}
    /// The user's answer (for `TrustHost` any text means yes). The next
    /// connection uses it.
    fn answer(&self, question: &Question, text: &str);
    /// `[remote]` of `config.toml` was read or changed.
    fn configure(&self, _: &crate::settings::RemoteSettings) {}
}

static CONNECTOR: RwLock<Option<Arc<dyn Connector>>> = RwLock::new(None);

/// Plugs in the implementation, once at startup.
pub fn install(connector: Arc<dyn Connector>) {
    *CONNECTOR.write().unwrap_or_else(PoisonError::into_inner) = Some(connector);
}

pub fn connector() -> Option<Arc<dyn Connector>> {
    CONNECTOR
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// The path and its backend, or `None` for a local path.
fn open(path: &Path) -> Option<io::Result<(Location, Arc<dyn Backend>)>> {
    let at = Location::parse(path)?;
    let Some(connector) = connector() else {
        return Some(Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "this build of Ferrite can't open remote locations (it needs the \"remote\" feature)",
        )));
    };
    Some(connector.connect(&at).map(|backend| (at, backend)))
}

fn open_remote(path: &Path) -> io::Result<(Location, Arc<dyn Backend>)> {
    open(path).unwrap_or_else(|| Err(io::Error::other("not a remote path")))
}

/// The entries of a remote folder; `None` for a local path.
pub fn list(dir: &Path, cancel: &CancelToken) -> Option<io::Result<Vec<Entry>>> {
    Some(open(dir)?.and_then(|(at, backend)| {
        let mut entries = backend.list(&at.path, cancel)?;
        entries.retain(|e| {
            let fine = usable(&e.name);
            if !fine {
                log::warn!("left out {:?} in {}: unusable name", e.name, dir.display());
            }
            fine
        });
        Ok(entries)
    }))
}

/// Whether something is at `path`, local or remote.
pub fn try_exists(path: &Path) -> io::Result<bool> {
    match open(path) {
        None => Ok(path.symlink_metadata().is_ok()),
        Some(opened) => {
            let (at, backend) = opened?;
            Ok(backend.stat(&at.path)?.is_some())
        }
    }
}

/// [`try_exists`], with errors as "no".
pub fn exists(path: &Path) -> bool {
    try_exists(path).unwrap_or(false)
}

/// What is at a remote `path`, if anything.
pub fn stat(path: &Path) -> io::Result<Option<Stat>> {
    open_remote(path).and_then(|(at, backend)| backend.stat(&at.path))
}

/// A local copy of a remote file, in a folder of its own so it keeps its
/// name (and with it its type). Removed when dropped, unless kept.
pub struct TempCopy {
    path: PathBuf,
    keep: bool,
}

impl TempCopy {
    /// Fetches `path`: at most `max` bytes of it, if given.
    pub fn fetch(path: &Path, max: Option<u64>, cancel: &CancelToken) -> io::Result<Self> {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let dir = temp_path("d");
        create_private_dir(&dir)?;
        let copy = Self {
            path: dir.join(local_name(&name)),
            keep: false,
        };
        fetch(path, &copy.path, max, cancel)?;
        Ok(copy)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Leaves the file for another program to open: read-only, as changes
    /// would not reach the server, and marked as coming from the network,
    /// so Windows is as careful with it as with a download.
    pub fn keep(mut self) -> io::Result<PathBuf> {
        #[cfg(windows)]
        {
            let mut zone = self.path.clone().into_os_string();
            zone.push(":Zone.Identifier");
            if let Err(err) = fs::write(zone, "[ZoneTransfer]\r\nZoneId=3\r\n") {
                log::warn!("could not mark {}: {err}", self.path.display());
            }
        }
        let mut permissions = fs::metadata(&self.path)?.permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&self.path, permissions)?;
        self.keep = true;
        Ok(self.path.clone())
    }
}

impl Drop for TempCopy {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_file(&self.path); // our own copy
            if let Some(dir) = self.path.parent() {
                let _ = fs::remove_dir(dir);
            }
        }
    }
}

/// `name` without what Windows does not allow in file names.
fn local_name(name: &str) -> String {
    if !cfg!(windows) {
        return name.to_owned();
    }
    let fixed = name.replace(|c: char| c.is_control() || "<>:\"/\\|?*".contains(c), "_");
    fixed.trim_end_matches(['.', ' ']).to_owned()
}

/// Copies a remote file to the new local file `to`. At most `max` bytes, if
/// given.
pub fn fetch(path: &Path, to: &Path, max: Option<u64>, cancel: &CancelToken) -> io::Result<()> {
    let (at, backend) = open_remote(path)?;
    let mut file = fs::File::create_new(to)?;
    let mut check = |_| {
        if cancel.is_cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(())
    };
    let fetched = backend.download(&at.path, max, &mut file, &mut check);
    if fetched.is_err() {
        drop(file);
        let _ = fs::remove_file(to); // the part we wrote ourselves
    }
    fetched
}

/// Renames on the same server. `None` if data has to be copied instead.
pub(crate) fn rename(from: &Path, to: &Path) -> Option<io::Result<()>> {
    let (a, b) = (Location::parse(from)?, Location::parse(to)?);
    a.same_server(&b)
        .then(|| open_remote(from).and_then(|(_, backend)| backend.rename(&a.path, &b.path)))
}

pub(crate) fn create_dir(path: &Path) -> Option<io::Result<()>> {
    Some(open(path)?.and_then(|(at, backend)| backend.create_dir(&at.path)))
}

/// Removes an empty folder; one with contents goes to the trash.
pub(crate) fn remove_dir(path: &Path) -> Option<io::Result<()>> {
    Some(open(path)?.and_then(|(at, backend)| {
        if backend.list(&at.path, &CancelToken::new())?.is_empty() {
            backend.remove_dir(&at.path)
        } else {
            to_trash(&at, backend.as_ref())
        }
    }))
}

pub(crate) fn create_file(path: &Path, data: &[u8]) -> Option<io::Result<()>> {
    Some(open(path)?.and_then(|(at, backend)| {
        backend.upload(&at.path, data.len() as u64, &mut &*data, &mut |_| Ok(()))
    }))
}

/// Moves a remote item to the trash of its server.
pub(crate) fn trash(path: &Path) -> Option<io::Result<()>> {
    Some(open(path)?.and_then(|(at, backend)| to_trash(&at, backend.as_ref())))
}

/// Identifies the original path in names of trash folders.
fn path_id(path: &str) -> String {
    let mut crc = flate2::Crc::new();
    crc.update(path.as_bytes());
    format!("{:08x}", crc.sum())
}

/// Each item gets its own folder, `<when>-<id of its path>`, so equal names
/// don't clash and the newest one of a path can be found.
fn to_trash(at: &Location, backend: &dyn Backend) -> io::Result<()> {
    let name = at.path.rsplit('/').next().unwrap_or_default();
    if name.is_empty() {
        return Err(io::Error::other("this is a whole server, not a folder"));
    }
    let trash = format!("{}/{TRASH_DIR}", backend.trash_parent()?);
    if at.path == trash || at.path.starts_with(&format!("{trash}/")) {
        return Err(io::Error::other("this is in the server's trash already"));
    }
    if backend.stat(&at.path)?.is_none() {
        return Err(io::ErrorKind::NotFound.into());
    }
    if backend.stat(&trash)?.is_none() {
        backend.create_dir(&trash)?;
    }
    let when = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let slot = format!("{trash}/{when:020}-{}", path_id(&at.path));
    backend.create_dir(&slot)?;
    backend
        .rename(&at.path, &format!("{slot}/{name}"))
        .inspect_err(|_| {
            let _ = backend.remove_dir(&slot); // still empty
        })
}

/// Brings back the most recently trashed item that was at `path`.
pub(crate) fn restore(path: &Path) -> Option<io::Result<()>> {
    Some(open(path)?.and_then(|(at, backend)| {
        let name = at.path.rsplit('/').next().unwrap_or_default();
        let trash = format!("{}/{TRASH_DIR}", backend.trash_parent()?);
        let suffix = format!("-{}", path_id(&at.path));
        let slot = backend
            .list(&trash, &CancelToken::new())?
            .into_iter()
            .map(|e| e.name)
            .filter(|n| n.ends_with(&suffix))
            .max()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "not found in the trash"))?;
        let slot = format!("{trash}/{slot}");
        backend.rename(&format!("{slot}/{name}"), &at.path)?;
        let _ = backend.remove_dir(&slot); // empty now
        Ok(())
    }))
}

/// One end of a copy.
enum Side {
    Local(PathBuf),
    Remote(String, Arc<dyn Backend>),
}

impl Side {
    fn new(path: &Path) -> io::Result<Self> {
        Ok(match open(path) {
            None => Self::Local(path.to_path_buf()),
            Some(opened) => {
                let (at, backend) = opened?;
                Self::Remote(at.path, backend)
            }
        })
    }

    fn join(&self, name: &str) -> Self {
        match self {
            Self::Local(p) => Self::Local(p.join(name)),
            Self::Remote(p, b) => Self::Remote(format!("{p}/{name}"), Arc::clone(b)),
        }
    }

    fn stat(&self) -> io::Result<Option<Stat>> {
        match self {
            Self::Local(p) => match fs::metadata(p) {
                Ok(m) => Ok(Some(Stat {
                    is_dir: m.is_dir(),
                    len: m.len(),
                    modified: m.modified().ok(),
                })),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e),
            },
            Self::Remote(p, b) => b.stat(p),
        }
    }

    /// Names in a folder, with whether each is a folder, and file sizes.
    fn list(&self) -> io::Result<Vec<(String, bool, u64)>> {
        match self {
            Self::Local(p) => fs::read_dir(p)?
                .map(|entry| {
                    let entry = entry?;
                    let name = entry.file_name().into_string().map_err(|name| {
                        io::Error::other(format!("{name:?} can't be written as text"))
                    })?;
                    // A linked folder could lead around in circles.
                    if entry.file_type()?.is_symlink() && entry.path().is_dir() {
                        let text = format!("{name} is a link to a folder, which can't be sent");
                        return Err(io::Error::new(io::ErrorKind::Unsupported, text));
                    }
                    let meta = fs::metadata(entry.path())?;
                    Ok((name, meta.is_dir(), meta.len()))
                })
                .collect(),
            Self::Remote(p, b) => {
                let entries = b.list(p, &CancelToken::new())?;
                let linked_dir = entries.iter().find(|e| e.is_symlink && e.is_dir());
                if let Some(link) = linked_dir {
                    let text =
                        format!("{} is a link to a folder, which can't be copied", link.name);
                    return Err(io::Error::new(io::ErrorKind::Unsupported, text));
                }
                if let Some(bad) = entries.iter().find(|e| !usable(&e.name)) {
                    let text = format!("{:?} can't be used as a file name here", bad.name);
                    return Err(io::Error::new(io::ErrorKind::InvalidData, text));
                }
                Ok(entries
                    .into_iter()
                    .filter(|e| e.kind != EntryKind::BrokenLink)
                    .map(|e| (e.name.clone(), e.is_dir(), e.size))
                    .collect())
            }
        }
    }

    /// Windows takes `a:b` for a hidden stream of the file `a`.
    fn check_name(&self) -> io::Result<()> {
        match self {
            Self::Local(p) if cfg!(windows) => {
                let name = p.file_name().unwrap_or_default().to_string_lossy();
                if name.contains(':') {
                    let text = format!("Windows does not allow the name {name}");
                    return Err(io::Error::new(io::ErrorKind::InvalidInput, text));
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn create_dir(&self) -> io::Result<()> {
        match self {
            Self::Local(p) => fs::create_dir(p),
            Self::Remote(p, b) => b.create_dir(p),
        }
    }

    fn remove(&self, is_dir: bool) -> io::Result<()> {
        match (self, is_dir) {
            (Self::Local(p), true) => fs::remove_dir(p),
            (Self::Local(p), false) => fs::remove_file(p),
            (Self::Remote(p, b), true) => b.remove_dir(p),
            (Self::Remote(p, b), false) => b.remove_file(p),
        }
    }
}

/// Copies a file or folder to a free path, where at least one end is remote.
/// Removes what it made if it fails.
pub(crate) fn copy(from: &Path, to: &Path, control: &Control) -> io::Result<()> {
    let (from, to) = (Side::new(from)?, Side::new(to)?);
    let stat = from.stat()?.ok_or(io::ErrorKind::NotFound)?;
    // List everything first, for the totals (and so a copy into the same
    // folder doesn't meet itself).
    let mut plan = vec![(from, to, stat.is_dir, stat.len)];
    let mut next = 0;
    while next < plan.len() {
        control.checkpoint()?;
        let (from, to, is_dir, _) = &plan[next];
        if *is_dir {
            let children: Vec<_> = from
                .list()?
                .into_iter()
                .map(|(name, is_dir, len)| (from.join(&name), to.join(&name), is_dir, len))
                .collect();
            plan.extend(children);
        }
        next += 1;
    }
    for (_, to, ..) in &plan {
        to.check_name()?;
    }
    let files = plan.iter().filter(|(_, _, is_dir, _)| !is_dir);
    control.add_totals(files.clone().count() as u64, files.map(|f| f.3).sum());

    for (i, (from, to, is_dir, len)) in plan.iter().enumerate() {
        let done = control.checkpoint().and_then(|()| {
            if *is_dir {
                to.create_dir()
            } else {
                copy_file(from, to, *len, control)?;
                control.file_done();
                Ok(())
            }
        });
        if let Err(err) = done {
            // Newest first, so folders are empty by their turn.
            for (_, made, is_dir, _) in plan[..i].iter().rev() {
                if let Err(err) = made.remove(*is_dir) {
                    log::warn!("could not clean up after a failed copy: {err}");
                }
            }
            return Err(err);
        }
    }
    Ok(())
}

fn copy_file(from: &Side, to: &Side, len: u64, control: &Control) -> io::Result<()> {
    let mut on_bytes = |n| {
        control.add_bytes(n);
        control.checkpoint()
    };
    match (from, to) {
        (Side::Local(from), Side::Remote(to, backend)) => {
            let mut file = fs::File::open(from)?;
            let len = file.metadata()?.len();
            backend.upload(to, len, &mut file, &mut on_bytes)
        }
        (Side::Remote(from, backend), Side::Local(to)) => {
            let mut file = fs::File::create_new(to)?;
            let result = backend
                .download(from, None, &mut file, &mut on_bytes)
                .and_then(|()| {
                    if let Some(time) = backend.stat(from)?.and_then(|s| s.modified) {
                        let _ = file.set_modified(time); // nice to have
                    }
                    Ok(())
                });
            if result.is_err() {
                drop(file);
                let _ = fs::remove_file(to); // the part we wrote ourselves
            }
            result
        }
        (Side::Remote(from, source), Side::Remote(to, backend)) => {
            // By way of a temporary file, so neither side waits for the other.
            let mut file = temp_file()?;
            source.download(from, None, &mut file, &mut |_| control.checkpoint())?;
            io::Seek::rewind(&mut file)?;
            backend.upload(to, len, &mut file, &mut on_bytes)
        }
        (Side::Local(from), Side::Local(to)) => fs::copy(from, to).map(|_| ()),
    }
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(dir)
}

/// The temporary folder is the user's own on Windows.
#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir(dir)
}

/// A new path in the system's temporary folder.
fn temp_path(kind: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let n = COUNT.fetch_add(1, Ordering::Relaxed);
    let when = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    std::env::temp_dir().join(format!("ferrite-{}-{when}-{n}.{kind}", std::process::id()))
}

/// An unnamed file that is gone once it is closed.
fn temp_file() -> io::Result<fs::File> {
    let path = temp_path("part");
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;
        options.custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&path)?;
    #[cfg(unix)]
    fs::remove_file(&path)?;
    Ok(file)
}

/// A pretend server for tests: `sftp://<name>` shows a local folder.
pub mod testing {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    static FOLDERS: Mutex<Option<HashMap<String, PathBuf>>> = Mutex::new(None);

    /// Makes `dir` available as `sftp://<name>`.
    pub fn serve(name: &str, dir: &Path) -> PathBuf {
        let mut folders = FOLDERS.lock().unwrap_or_else(PoisonError::into_inner);
        folders
            .get_or_insert_default()
            .insert(name.to_owned(), dir.to_path_buf());
        install(Arc::new(Folders));
        PathBuf::from(format!("sftp://{name}"))
    }

    /// `dir` as if it were on a server.
    pub fn folder(dir: &Path) -> Arc<dyn Backend> {
        Arc::new(Folder(dir.to_path_buf()))
    }

    struct Folders;

    impl Connector for Folders {
        fn connect(&self, at: &Location) -> io::Result<Arc<dyn Backend>> {
            let folders = FOLDERS.lock().unwrap_or_else(PoisonError::into_inner);
            let dir = folders.as_ref().and_then(|f| f.get(&at.authority));
            match dir {
                Some(dir) => Ok(folder(dir)),
                None => Err(io::Error::other("no such server")),
            }
        }
        fn question(&self) -> Option<Question> {
            None
        }
        fn answer(&self, _: &Question, _: &str) {}
    }

    struct Folder(PathBuf);

    impl Folder {
        fn at(&self, path: &str) -> PathBuf {
            path.split('/')
                .filter(|n| !n.is_empty())
                .fold(self.0.clone(), |p, n| p.join(n))
        }
    }

    impl Backend for Folder {
        fn list(&self, dir: &str, _: &CancelToken) -> io::Result<Vec<Entry>> {
            fs::read_dir(self.at(dir))?
                .map(|e| Ok(crate::listing::read_entry(&e?)))
                .collect()
        }
        fn stat(&self, path: &str) -> io::Result<Option<Stat>> {
            Side::Local(self.at(path)).stat()
        }
        fn download(
            &self,
            path: &str,
            max: Option<u64>,
            out: &mut (dyn Write + Send),
            on_bytes: OnBytes,
        ) -> io::Result<()> {
            let file = fs::File::open(self.at(path))?;
            let n = io::copy(&mut file.take(max.unwrap_or(u64::MAX)), out)?;
            on_bytes(n)
        }
        fn upload(
            &self,
            path: &str,
            _: u64,
            data: &mut (dyn Read + Send),
            on_bytes: OnBytes,
        ) -> io::Result<()> {
            let mut file = fs::File::create_new(self.at(path))?;
            let n = io::copy(data, &mut file)?;
            on_bytes(n)
        }
        fn create_dir(&self, path: &str) -> io::Result<()> {
            fs::create_dir(self.at(path))
        }
        fn rename(&self, from: &str, to: &str) -> io::Result<()> {
            if self.stat(to)?.is_some() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            fs::rename(self.at(from), self.at(to))
        }
        fn remove_file(&self, path: &str) -> io::Result<()> {
            fs::remove_file(self.at(path))
        }
        fn remove_dir(&self, path: &str) -> io::Result<()> {
            fs::remove_dir(self.at(path))
        }
        fn trash_parent(&self) -> io::Result<String> {
            Ok(String::new())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_remote_paths_however_they_were_joined() {
        let at = Location::parse(Path::new("sftp://me@host:2222/srv/www/")).unwrap();
        assert_eq!(at.root(), "sftp://me@host:2222");
        assert_eq!(at.path, "/srv/www");
        let joined = at.to_path().join("a b").join("c.txt");
        assert_eq!(Location::parse(&joined).unwrap().path, "/srv/www/a b/c.txt");
        let bucket = Path::new("s3://photos");
        assert!(is_root(bucket) && !is_root(&bucket.join("2026")));
        assert_eq!(Location::parse(&bucket.join("2026")).unwrap().path, "/2026");
        let up = Location::parse(Path::new("s3://b/x/../../y")).unwrap();
        assert_eq!(up.path, "/y");
        let parent = joined.parent().unwrap();
        assert_eq!(Location::parse(parent).unwrap().path, "/srv/www/a b");
        for local in [
            "C:\\sftp",
            "/sftp/x",
            "sftp",
            "http://host/x",
            "sftp:",
            "sftp://",
        ] {
            assert!(!is_remote(Path::new(local)), "{local}");
        }
    }

    #[test]
    fn names_from_the_server_stay_in_their_folder() {
        assert!(usable("a b.txt") && usable("...") && usable(".git"));
        for name in ["", ".", "..", "a/b", "/etc", "a/"] {
            assert!(!usable(name), "{name}");
        }
        if cfg!(windows) {
            assert!(!usable("C:x") && !usable("..\\x") && !usable("a\\b"));
            assert_eq!(local_name("12:30 <a>.txt."), "12_30 _a_.txt");
        }
    }

    #[test]
    fn temporary_copies_go_away_unless_kept() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("a.txt"), "hello").unwrap();
        let file = testing::serve("temp-copies", tmp.path()).join("a.txt");
        let cancel = CancelToken::new();
        let copy = TempCopy::fetch(&file, Some(4), &cancel).unwrap();
        let path = copy.path().to_path_buf();
        assert_eq!(fs::read(&path).unwrap(), b"hell");
        drop(copy);
        assert!(!path.exists() && !path.parent().unwrap().exists());
        let kept = TempCopy::fetch(&file, None, &cancel)
            .unwrap()
            .keep()
            .unwrap();
        assert_eq!(kept.file_name().unwrap(), "a.txt");
        let mut permissions = fs::metadata(&kept).unwrap().permissions();
        assert!(permissions.readonly());
        #[cfg(windows)]
        #[expect(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        #[cfg(unix)]
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o600);
        fs::set_permissions(&kept, permissions).unwrap();
        fs::remove_dir_all(kept.parent().unwrap()).unwrap();
        let gone = file.with_file_name("gone.txt");
        assert!(TempCopy::fetch(&gone, None, &cancel).is_err());
    }

    #[test]
    fn failed_copies_leave_nothing_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let (local, served) = (tmp.path().join("local"), tmp.path().join("served"));
        fs::create_dir_all(local.join("sub")).unwrap();
        fs::write(local.join("a.txt"), "a").unwrap();
        fs::write(local.join("sub").join("b.txt"), "b").unwrap();
        fs::create_dir(&served).unwrap();
        let root = testing::serve("failing", &served);
        let control = Control::default();
        control.cancel();
        assert!(copy(&local, &root.join("x"), &control).is_err());
        assert_eq!(fs::read_dir(&served).unwrap().count(), 0);
        let control = Control::default();
        copy(&local, &root.join("x"), &control).unwrap();
        assert_eq!(control.progress().files, 2);
        assert_eq!(control.progress().bytes, control.progress().total_bytes);
        // And back again.
        copy(&root.join("x"), &tmp.path().join("back"), &control).unwrap();
        let back = tmp.path().join("back").join("sub").join("b.txt");
        assert_eq!(fs::read_to_string(back).unwrap(), "b");
    }
}
