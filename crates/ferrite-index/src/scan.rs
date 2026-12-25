//! A whole-drive scan: a second index that covers everything on a drive,
//! with nothing skipped. While it exists it answers sizes, file types,
//! largest files and size trees for every folder on the drive, and follows
//! changes like the main index does.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use ferrite_core::jobs::CancelToken;
use ferrite_core::size_tree::Node;
use notify::{RecursiveMode, Watcher};

use crate::crawl::{self, CrawlOptions};
use crate::index::{Index, Record};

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
}

pub(crate) enum Message {
    Found(Vec<Record>),
    /// Every folder was read. `used` is the drive's used space, when `root`
    /// is a drive.
    Done {
        used: Option<u64>,
    },
    Changed(notify::Event),
}

/// Changes on a drive never stop, so they are applied in large steps.
const DEBOUNCE: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 2000 });

pub(crate) struct Scan {
    /// Tells messages of this scan from those of an older one.
    pub id: u64,
    /// The one root, nothing skipped.
    options: CrawlOptions,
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
    /// Starts reading `root`; messages come back through `tx`.
    pub fn start<M: Send + 'static>(
        id: u64,
        root: PathBuf,
        tx: Sender<M>,
        wrap: impl Fn(Message) -> M + Clone + Send + 'static,
    ) -> Self {
        let options = CrawlOptions {
            skip: Vec::new(),
            ..CrawlOptions::new(vec![root.clone()])
        };
        let stop = CancelToken::new();
        let denied = Arc::new(AtomicU64::new(0));
        let watcher = watch(&root, tx.clone(), wrap.clone());
        let (walk, token, count) = (options.clone(), stop.clone(), Arc::clone(&denied));
        let spawned = std::thread::Builder::new()
            .name("ferrite-scan".into())
            .spawn(move || {
                ferrite_core::priority::lower_current_thread();
                let root = &walk.roots[0];
                crawl::crawl_counting(root, &walk, &token, &count, |batch| {
                    let _ = tx.send(wrap(Message::Found(batch)));
                });
                if token.is_cancelled() {
                    return;
                }
                let drives = ferrite_core::drives::list();
                let used = drives.iter().find(|d| d.root == *root).map(|d| d.used());
                let _ = tx.send(wrap(Message::Done { used }));
            });
        if let Err(err) = spawned {
            log::warn!("could not start a drive scan: {err}");
        }
        Self {
            id,
            options,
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
            Message::Done { used } => {
                self.index.finish();
                self.used = used;
                self.status.done = true;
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
            None => gone.push(path.clone()),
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
