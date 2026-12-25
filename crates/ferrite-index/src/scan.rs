//! A whole-drive scan: a second index that covers everything on a drive,
//! with nothing skipped. While it exists it answers sizes, file types,
//! largest files and size trees for every folder on the drive, and follows
//! changes like the main index does. It is saved too: analyzing the drive
//! again loads the last scan and re-reads only the folders that changed.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use ferrite_core::change_journal::Mark;
use ferrite_core::jobs::CancelToken;
use ferrite_core::size_tree::Node;
use notify::{RecursiveMode, Watcher};

use crate::admin_scan;
use crate::catch_up;
use crate::crawl::{self, CrawlOptions};
use crate::index::{Index, Record};
use crate::save::{self, Saved};

/// How far a scan is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanStatus {
    pub root: PathBuf,
    pub files: u64,
    pub bytes: u64,
    /// Folders that could not be read (no access).
    pub denied: u64,
    pub elapsed: Duration,
    pub done: bool,
    /// Why the scan went on without administrator rights, if it did.
    pub problem: Option<String>,
}

pub(crate) enum Message {
    Found(Vec<Record>),
    /// Every folder was read. `used` is the drive's used space, when `root`
    /// is a drive.
    Done {
        used: Option<u64>,
        marks: Vec<Mark>,
    },
    /// The whole index at once, saved earlier or from the file table.
    Ready {
        saved: Box<Saved>,
        used: Option<u64>,
        /// Worth writing to the file again.
        save: bool,
    },
    /// Files and bytes so far, before [`Message::Ready`].
    Progress(u64, u64),
    /// Reading as administrator failed; the folders are walked instead.
    Problem(String),
    Changed(notify::Event),
}

/// A saved scan is written again when it is this old or this many folders
/// changed, so that catching up stays quick.
const RESAVE_AFTER: Duration = Duration::from_secs(24 * 3600);
const RESAVE_FOLDERS: usize = 1000;

/// Changes on a drive never stop, so they are applied in large steps.
const DEBOUNCE: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 2000 });

pub(crate) struct Scan {
    /// Tells messages of this scan from those of an older one.
    pub id: u64,
    /// The one root, nothing skipped.
    options: CrawlOptions,
    /// Asked to read the file table as administrator.
    pub admin: bool,
    pub index: Index,
    pub status: ScanStatus,
    denied: Arc<AtomicU64>,
    used: Option<u64>,
    started: Instant,
    stop: CancelToken,
    _watcher: Option<notify::RecommendedWatcher>,
    changed: BTreeSet<PathBuf>,
    due: Option<Instant>,
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Scan {
    /// Starts reading the one root in `options`; messages come back through
    /// `tx`.
    pub fn start<M: Send + 'static>(
        id: u64,
        options: CrawlOptions,
        admin: bool,
        tx: Sender<M>,
        wrap: impl Fn(Message) -> M + Clone + Send + 'static,
    ) -> Self {
        let root = options.roots[0].clone();
        let stop = CancelToken::new();
        let denied = Arc::new(AtomicU64::new(0));
        let watcher = watch(&root, tx.clone(), wrap.clone());
        let (walk, token, count) = (options.clone(), stop.clone(), Arc::clone(&denied));
        let spawned = std::thread::Builder::new()
            .name("ferrite-scan".into())
            .spawn(move || {
                ferrite_core::priority::lower_current_thread();
                read(&walk, admin, &token, &count, &|message| {
                    let _ = tx.send(wrap(message));
                });
            });
        if let Err(err) = spawned {
            log::warn!("could not start a drive scan: {err}");
        }
        Self {
            id,
            options,
            admin,
            index: Index::default(),
            status: ScanStatus {
                root,
                ..ScanStatus::default()
            },
            denied,
            used: None,
            started: Instant::now(),
            stop,
            _watcher: watcher,
            changed: BTreeSet::new(),
            due: None,
        }
    }

    /// Whether it answers for the contents of `dir`.
    pub fn covers(&self, dir: &Path) -> bool {
        dir.starts_with(&self.status.root)
    }

    pub fn receive(&mut self, message: Message) {
        match message {
            Message::Found(records) => {
                for r in records.iter().filter(|r| !r.is_dir) {
                    self.status.files += 1;
                    self.status.bytes += r.size;
                }
                self.index.extend(records);
            }
            Message::Done { used, marks } => {
                self.index.finish();
                self.used = used;
                self.status.done = true;
                self.save(marks);
            }
            Message::Ready { saved, used, save } => {
                self.index = saved.index;
                (self.status.files, self.status.bytes) = self.index.totals();
                self.denied.store(saved.denied, Ordering::Relaxed);
                self.used = used;
                self.status.done = true;
                if save {
                    self.save(saved.marks);
                }
            }
            Message::Progress(files, bytes) => {
                (self.status.files, self.status.bytes) = (files, bytes);
            }
            Message::Problem(text) => {
                (self.status.files, self.status.bytes) = (0, 0);
                self.status.problem = Some(text);
            }
            Message::Changed(event) => {
                if !event.kind.is_access() {
                    self.changed.extend(event.paths);
                    self.due.get_or_insert_with(|| Instant::now() + DEBOUNCE);
                }
            }
        }
        if !self.status.done {
            self.status.elapsed = self.started.elapsed();
        }
        self.status.denied = self.denied.load(Ordering::Relaxed);
    }

    /// Writes a copy to the file. Without journal positions it could never
    /// be used again.
    fn save(&self, marks: Vec<Mark>) {
        if let Some(file) = self.options.cache.clone().filter(|_| !marks.is_empty()) {
            let saved = Saved {
                index: self.index.clone(),
                marks,
                denied: self.denied.load(Ordering::Relaxed),
            };
            save::save_in_background(file, self.options.clone(), saved);
        }
    }

    /// Applies changes once they are due; true when there were any.
    pub fn apply_changes(&mut self) -> bool {
        if !self.status.done || self.due.is_none_or(|due| Instant::now() < due) {
            return false;
        }
        self.due = None;
        let changed = std::mem::take(&mut self.changed);
        refresh(&mut self.index, &self.options, &self.stop, &changed);
        true
    }

    /// A block for what the scan could not read, when `dir` is the whole
    /// drive: the used space no file accounts for.
    pub fn unread(&self, dir: &Path) -> Option<Node> {
        if dir != self.status.root || self.status.denied == 0 {
            return None;
        }
        let missing = self.used?.saturating_sub(self.status.bytes);
        Some(Node {
            locked: self.status.denied as usize,
            ..Node::file("", missing)
        })
    }
}

/// Everything in `root`, nothing skipped.
pub(crate) fn options(root: &Path) -> CrawlOptions {
    CrawlOptions {
        skip: Vec::new(),
        ..CrawlOptions::new(vec![root.to_path_buf()])
    }
}

/// Where the scan of `root` is saved, next to the main index.
pub(crate) fn file_for(root: &Path, main: Option<&Path>) -> Option<PathBuf> {
    let hash = blake3::hash(root.to_string_lossy().to_lowercase().as_bytes()).to_hex();
    Some(main?.with_file_name(format!("scan-{}.bin", &hash[..16])))
}

/// Scans on the scan's thread: from the file if it can catch up, else from
/// the file table as administrator if asked to, else folder by folder.
fn read(
    options: &CrawlOptions,
    admin: bool,
    stop: &CancelToken,
    denied: &AtomicU64,
    send: &dyn Fn(Message),
) {
    let root = &options.roots[0];
    let used = || {
        let drives = ferrite_core::drives::list();
        drives.iter().find(|d| d.root == *root).map(|d| d.used())
    };
    let saved = restore(options, stop);
    if let Some((saved, save)) = saved.filter(|(s, _)| !admin || s.denied == 0) {
        send(Message::Ready {
            saved: Box::new(saved),
            used: used(),
            save,
        });
        return;
    }
    let marks = catch_up::marks_for(options);
    if admin {
        let read = admin_scan::read(options, stop, &mut |files, bytes| {
            send(Message::Progress(files, bytes));
        });
        match read {
            Ok(saved) => {
                send(Message::Ready {
                    saved: Box::new(Saved { marks, ..saved }),
                    used: used(),
                    save: true,
                });
                return;
            }
            Err(_) if stop.is_cancelled() => return,
            Err(err) => {
                log::warn!("no scan as administrator: {err}");
                send(Message::Problem(err));
            }
        }
    }
    crawl::crawl_counting(root, options, stop, denied, |batch| {
        send(Message::Found(batch));
    });
    if !stop.is_cancelled() {
        send(Message::Done {
            used: used(),
            marks,
        });
    }
}

/// The scan saved for these options, brought up to date, and whether it
/// changed enough to be saved again.
fn restore(options: &CrawlOptions, stop: &CancelToken) -> Option<(Saved, bool)> {
    let file = options.cache.as_deref()?;
    let start = Instant::now();
    let mut saved = save::load(file, options)?;
    let Some(changes) = catch_up::changes_since(&saved.marks, options, stop) else {
        log::info!("the change journal can't tell what changed: scanning again");
        return None;
    };
    let old = save::age(file).is_none_or(|age| age > RESAVE_AFTER);
    let again = old || changes.folders.len() > RESAVE_FOLDERS;
    saved.marks = changes.marks;
    let new = catch_up::merge(&mut saved.index, changes.folders);
    refresh(&mut saved.index, options, stop, &new);
    log::info!(
        "loaded the last scan of {}: {} records in {:?}",
        options.roots[0].display(),
        saved.index.len(),
        start.elapsed()
    );
    (!stop.is_cancelled()).then_some((saved, again))
}

fn watch<M: Send + 'static>(
    root: &Path,
    tx: Sender<M>,
    wrap: impl Fn(Message) -> M + Send + 'static,
) -> Option<notify::RecommendedWatcher> {
    // Linux needs one watch per folder, far too many for a drive.
    if cfg!(target_os = "linux") {
        return None;
    }
    let watcher = notify::recommended_watcher(move |event| {
        if let Ok(event) = event {
            let _ = tx.send(wrap(Message::Changed(event)));
        }
    });
    let watched = watcher.and_then(|mut w| {
        w.watch(root, RecursiveMode::Recursive)?;
        Ok(w)
    });
    watched
        .map_err(|err| log::warn!("not watching {}: {err}", root.display()))
        .ok()
}

/// Re-reads each changed path: gone paths (and their contents) leave the
/// index, new folders are crawled, the rest are refreshed.
pub(crate) fn refresh(
    index: &mut Index,
    options: &CrawlOptions,
    stop: &CancelToken,
    changed: &BTreeSet<PathBuf>,
) {
    let mut gone = Vec::new();
    let mut fresh = Vec::new();
    // Sorted, so a new folder comes before its contents, which its crawl
    // already covers.
    let mut crawled: Vec<&Path> = Vec::new();
    let paths: Vec<&Path> = changed.iter().map(PathBuf::as_path).collect();
    let ids = index.find_all(&paths);
    for (path, id) in changed.iter().zip(ids) {
        if crawled.iter().any(|dir| path.starts_with(dir)) {
            continue;
        }
        match crawl::record_for(path) {
            None if catch_up::is_gone(path) => gone.push(path.clone()),
            None => {} // no access: keep what is known
            Some(record) if record.is_dir && !id.is_some_and(|id| index.is_dir(id)) => {
                gone.push(path.clone());
                crawled.push(path);
                fresh.extend(crawl::crawl_here(path, options, stop));
            }
            Some(record) => fresh.push(record),
        }
    }
    index.update(&gone, fresh);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_saved_scan_catches_up() {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let root = PathBuf::from(root.to_str().unwrap().trim_start_matches(r"\\?\"));
        let cache = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.join("target/old")).unwrap();
        fs::write(root.join("target/old/a"), [0u8; 10]).unwrap();
        fs::write(root.join("target/gone"), [0u8; 10]).unwrap();
        let options = CrawlOptions {
            roots: vec![root.clone()],
            skip: Vec::new(),
            cache: file_for(&root, Some(&cache.path().join("index.bin"))),
        };
        let stop = CancelToken::new();
        let run = || {
            let messages = std::cell::RefCell::new(Vec::new());
            read(&options, false, &stop, &AtomicU64::new(0), &|m| {
                messages.borrow_mut().push(m);
            });
            messages.into_inner()
        };
        let mut index = Index::default();
        let mut marks = Vec::new();
        for message in run() {
            match message {
                Message::Found(records) => index.extend(records),
                Message::Done { marks: m, .. } => marks = m,
                _ => panic!("nothing was saved yet"),
            }
        }
        index.finish();
        assert_eq!(index.totals(), (2, 20));
        // Drives without a journal (some CI machines) are always walked.
        if marks.is_empty() {
            return;
        }
        let saved = Saved {
            index,
            marks,
            denied: 4,
        };
        save::save(options.cache.as_deref().unwrap(), &options, &saved).unwrap();

        fs::remove_file(root.join("target/gone")).unwrap();
        fs::create_dir_all(root.join("new/deep")).unwrap();
        fs::write(root.join("new/deep/b"), [0u8; 5]).unwrap();
        let mut messages = run();
        let Some(Message::Ready { saved, save, .. }) = messages.pop() else {
            panic!("the saved scan was not used");
        };
        assert!(messages.is_empty());
        assert_eq!((saved.denied, save), (4, false));
        assert_eq!(saved.index.totals(), (2, 15));
        assert!(saved.index.find(&root.join("new/deep/b")).is_some());
    }
}
