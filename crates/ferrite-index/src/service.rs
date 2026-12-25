//! The index service: one thread owns the [`Index`], crawls the roots, keeps
//! it live with `notify`, and answers requests by message. The UI never
//! touches the index directly, so it never waits on it.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, Sender, select};
use ferrite_core::change_journal::{self, Mark};
use ferrite_core::jobs::CancelToken;
use ferrite_core::size_tree::Node;
use notify::{RecursiveMode, Watcher};

use crate::crawl::{self, CrawlOptions};
use crate::filter::Query;
use crate::index::{Index, Record};
use crate::scan::{self, Scan, ScanStatus};
use crate::sizes::{self, DirSizes};

/// Requests to the service.
#[derive(Clone, Debug)]
pub enum Request {
    /// Search; a newer search cancels an older one still running.
    Search {
        id: u64,
        query: String,
        limit: usize,
        /// For `tag:` filters: the tagged paths.
        only: Option<Arc<HashSet<String>>>,
    },
    /// Files modified since `since` (unix seconds), newest first.
    Recent { id: u64, since: i64, limit: usize },
    /// Sizes of a folder's children; a newer request cancels an older one.
    Sizes { id: u64, dir: PathBuf },
    /// Bytes and files per extension under `dir`.
    Types { id: u64, dir: PathBuf },
    /// Everything under `dir` as a size tree; a newer request cancels an
    /// older one.
    Tree { id: u64, dir: PathBuf },
    /// The biggest files under `dir` passing `query` (text and filters).
    Largest {
        id: u64,
        dir: PathBuf,
        query: String,
        limit: usize,
        only: Option<Arc<HashSet<String>>>,
    },
    /// Read everything on the drive at `root` (nothing skipped) and keep it
    /// for this session. A finished scan of the same drive is kept.
    Scan { root: PathBuf },
    /// Stop a scan that has not finished.
    CancelScan,
    /// Stop measuring and watching anything under `root` (a drive that is
    /// about to be ejected).
    Release { root: PathBuf },
    /// Panics inside the service (tests of the supervisor).
    #[cfg(test)]
    Crash,
}

/// One result row, self-contained so the UI needs no index access.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub path: PathBuf,
    pub name: String,
    pub parent: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: i64,
    /// Matched character indices in `name`.
    pub matched: Vec<u32>,
}

#[derive(Debug)]
pub enum Response {
    /// Crawl progress: records so far, and whether the first crawl is done.
    Progress {
        records: usize,
        done: bool,
    },
    Search {
        id: u64,
        hits: Vec<Found>,
        total: usize,
        elapsed: Duration,
    },
    Recent {
        id: u64,
        files: Vec<Found>,
    },
    Sizes {
        id: u64,
        sizes: DirSizes,
    },
    Types {
        id: u64,
        dir: PathBuf,
        types: Vec<sizes::TypeTotal>,
        /// `dir` is inside the indexed roots (otherwise `types` is empty).
        covered: bool,
    },
    /// A drive scan started, got further, finished, or (`None`) is gone.
    Scan(Option<ScanStatus>),
    Tree {
        id: u64,
        dir: PathBuf,
        tree: Arc<Node>,
        elapsed: Duration,
        /// Some of it had to be read from the disk.
        walked: bool,
    },
    Largest {
        id: u64,
        files: Vec<Found>,
        elapsed: Duration,
        /// The folder is outside the index and was walked instead.
        walked: bool,
    },
}

enum Internal {
    Crawled(Vec<Record>),
    /// From the drive scan with this id.
    Scan(u64, scan::Message),
    /// The crawl finished; where the journals stood when it began.
    CrawlDone(Vec<Mark>),
    /// What is now in each folder that changed since the index was saved
    /// (`None` for a folder that can't be read), and the journals' new
    /// positions.
    CaughtUp {
        folders: Vec<(PathBuf, Option<Vec<Record>>)>,
        marks: Vec<Mark>,
    },
    /// The journals can't tell what changed: crawl again.
    CantCatchUp,
    /// A size job listed its folder: files with sizes, folders to walk.
    Listed {
        job: u64,
        files: Vec<(String, u64)>,
        walk: Vec<String>,
    },
    /// A size job finished one child folder.
    Walked {
        job: u64,
        name: String,
        size: u64,
    },
}

/// The saved index is written at most this often, to spare SSDs.
const SAVE_INTERVAL: Duration = Duration::from_secs(600);
/// Journal positions are noted this long before a save, so changes whose
/// events were still on their way are read again next time.
const SAVE_DELAY: Duration = Duration::from_secs(5);

/// How often a running scan reports, and at most how often a finished one
/// says that files changed.
const SCAN_REPORT: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 500 });
const SCAN_CHANGES: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 5000 });

/// Most walked folder totals kept to show at once next time.
const MAX_CACHED_WALKS: usize = 20_000;
/// Quiet time after a change in walked folders before measuring again,
/// and the least time between two such re-walks.
const REWALK_DEBOUNCE: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 1000 });
const REWALK_INTERVAL: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 5000 });

/// Watches the walked parts of the folder being measured (they are outside
/// the index, so its watcher doesn't see them).
struct SizeWatch {
    dir: PathBuf,
    _watcher: notify::RecommendedWatcher,
    /// When the next re-walk is due (after a change).
    due: Option<Instant>,
    last: Instant,
}

/// Measuring one folder's children.
struct SizeJob {
    /// Tells this job's walk apart from older ones.
    job: u64,
    /// The request id the job answers (a repeat request for the same
    /// folder takes over the running walk instead of starting again).
    id: Arc<AtomicU64>,
    sizes: DirSizes,
    /// Final sizes of walked folders so far (kept over index refreshes).
    walked: HashMap<String, u64>,
    /// The folder is inside the indexed roots.
    covered: bool,
}

/// The UI's side of the service.
pub struct IndexHandle {
    tx: Sender<Request>,
    rx: Receiver<Response>,
    latest_search: Arc<AtomicU64>,
    latest_sizes: Arc<AtomicU64>,
    latest_largest: Arc<AtomicU64>,
    latest_tree: Arc<AtomicU64>,
    next_id: u64,
    stop: CancelToken,
}

impl IndexHandle {
    /// Starts crawling `options.roots` and watching them. `waker` is called
    /// whenever a response is ready.
    pub fn start(options: CrawlOptions, waker: impl Fn() + Send + Sync + 'static) -> Self {
        let (tx, requests) = crossbeam_channel::unbounded();
        let (responses, rx) = crossbeam_channel::unbounded();
        let latest_search = Arc::new(AtomicU64::new(0));
        let latest_sizes = Arc::new(AtomicU64::new(0));
        let latest_largest = Arc::new(AtomicU64::new(0));
        let latest_tree = Arc::new(AtomicU64::new(0));
        let stop = CancelToken::new();
        let waker: Arc<dyn Fn() + Send + Sync> = Arc::new(waker);
        let make = {
            let (latest_search, latest_sizes, latest_largest, latest_tree, stop) = (
                Arc::clone(&latest_search),
                Arc::clone(&latest_sizes),
                Arc::clone(&latest_largest),
                Arc::clone(&latest_tree),
                stop.clone(),
            );
            move || Service {
                index: Index::default(),
                options: options.clone(),
                responses: responses.clone(),
                waker: Arc::clone(&waker),
                latest_search: Arc::clone(&latest_search),
                latest_sizes: Arc::clone(&latest_sizes),
                latest_largest: Arc::clone(&latest_largest),
                latest_tree: Arc::clone(&latest_tree),
                stop: stop.clone(),
                crawled: false,
                building: None,
                missed: BTreeSet::new(),
                saves: Saves::default(),
                scan: None,
                scan_reported: None,
                scan_changed: false,
                shown_sizes: None,
                waiting_tree: None,
                internal: None,
                size_job: None,
                next_job: 0,
                walk_cache: HashMap::new(),
                size_events: None,
                size_watch: None,
            }
        };
        let supervisor_stop = stop.clone();
        let spawned = std::thread::Builder::new()
            .name("ferrite-index".into())
            .spawn(move || supervise(make, &requests, &supervisor_stop));
        if let Err(err) = spawned {
            log::warn!("could not start the index: {err}");
        }
        Self {
            tx,
            rx,
            latest_search,
            latest_sizes,
            latest_largest,
            latest_tree,
            next_id: 0,
            stop,
        }
    }

    /// Asks for totals per file type under `dir` (answered as
    /// [`Response::Types`]).
    pub fn types(&mut self, dir: &Path) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        let _ = self.tx.send(Request::Types {
            id,
            dir: dir.to_path_buf(),
        });
        id
    }

    /// Asks for everything under `dir` as a size tree (answered as
    /// [`Response::Tree`]). Older requests are abandoned.
    pub fn tree(&mut self, dir: &Path) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.latest_tree.store(id, Ordering::Relaxed);
        let _ = self.tx.send(Request::Tree {
            id,
            dir: dir.to_path_buf(),
        });
        id
    }

    /// Scans the whole drive at `root` (reported as [`Response::Scan`]).
    pub fn scan(&mut self, root: &Path) {
        let _ = self.tx.send(Request::Scan {
            root: root.to_path_buf(),
        });
    }

    /// Stops an unfinished scan; a finished one stays.
    pub fn cancel_scan(&mut self) {
        let _ = self.tx.send(Request::CancelScan);
    }

    /// Abandons a tree still being read (the disk map was closed).
    pub fn cancel_tree(&mut self) {
        self.latest_tree.store(0, Ordering::Relaxed);
    }

    /// Asks for the `limit` biggest files under `dir` (answered as
    /// [`Response::Largest`]). Older requests are abandoned.
    pub fn largest(
        &mut self,
        dir: &Path,
        query: &str,
        limit: usize,
        only: Option<Arc<HashSet<String>>>,
    ) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.latest_largest.store(id, Ordering::Relaxed);
        let _ = self.tx.send(Request::Largest {
            id,
            dir: dir.to_path_buf(),
            query: query.to_owned(),
            limit,
            only,
        });
        id
    }

    /// Sends a search; returns its id. Older searches are abandoned.
    pub fn search(&mut self, query: &str, limit: usize) -> u64 {
        self.search_within(query, limit, None)
    }

    /// Like [`Self::search`]; `tag:` filters keep only paths in `only`.
    pub fn search_within(
        &mut self,
        query: &str,
        limit: usize,
        only: Option<Arc<HashSet<String>>>,
    ) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.latest_search.store(id, Ordering::Relaxed);
        let _ = self.tx.send(Request::Search {
            id,
            query: query.to_owned(),
            limit,
            only,
        });
        id
    }

    pub fn recent(&mut self, since: i64, limit: usize) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        let _ = self.tx.send(Request::Recent { id, since, limit });
        id
    }

    /// Asks for the sizes of `dir`'s children (answered as
    /// [`Response::Sizes`]).
    pub fn sizes(&mut self, dir: &Path) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.latest_sizes.store(id, Ordering::Relaxed);
        let _ = self.tx.send(Request::Sizes {
            id,
            dir: dir.to_path_buf(),
        });
        id
    }

    /// Lets go of `root` (a drive about to be ejected): cancels a size walk
    /// there and stops watching it.
    pub fn release(&mut self, root: &Path) {
        self.next_id += 1;
        self.latest_sizes.store(self.next_id, Ordering::Relaxed);
        self.cancel_tree();
        let _ = self.tx.send(Request::Release {
            root: root.to_path_buf(),
        });
    }

    pub fn try_recv(&self) -> Option<Response> {
        self.rx.try_recv().ok()
    }

    /// Waits for a response. For tests and tools, never the UI.
    pub fn recv_timeout(&self, timeout: Duration) -> Option<Response> {
        self.rx.recv_timeout(timeout).ok()
    }
}

impl Drop for IndexHandle {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// File system changes are applied in batches this often.
const DEBOUNCE: Duration = Duration::from_millis(250);

/// How many times the service is started again after it panicked.
const MAX_RESTARTS: u32 = 5;

/// Runs the service, starting a fresh one (which crawls again) if it
/// panics, so one bug doesn't leave search dead for the whole session.
fn supervise(make: impl Fn() -> Service, requests: &Receiver<Request>, stop: &CancelToken) {
    for attempt in 0..=MAX_RESTARTS {
        let mut service = make();
        if attempt > 0 {
            // The saved index may be what went wrong.
            service.saves.skip_loading = true;
            service.send(Response::Progress {
                records: 0,
                done: false,
            });
        }
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            service.run(requests);
        }));
        let Err(payload) = outcome else { return };
        let message = ferrite_core::logging::panic_message(&*payload);
        log::error!("the index stopped ({message}); starting it again");
        if stop.is_cancelled() {
            return;
        }
        std::thread::sleep(Duration::from_millis(200 * u64::from(attempt + 1)));
    }
    log::error!("the index failed {MAX_RESTARTS} times in a row; search is off until restart");
}

/// When the index is saved.
#[derive(Default)]
struct Saves {
    skip_loading: bool,
    /// Something changed since the last save.
    dirty: bool,
    last: Option<Instant>,
    /// Positions for the save about to happen, and since when.
    noted: Option<(Instant, Vec<Mark>)>,
}

/// Logs what kept the service from answering for long.
struct Busy {
    since: Instant,
}

impl Busy {
    fn since(since: Instant, what: &str) -> Self {
        let mut busy = Self { since };
        busy.next(what);
        busy
    }

    fn next(&mut self, what: &str) {
        let took = self.since.elapsed();
        if took >= Duration::from_millis(250) {
            log::debug!("the index was busy with {what} for {took:?}");
        }
        self.since = Instant::now();
    }
}

struct Service {
    index: Index,
    options: CrawlOptions,
    responses: Sender<Response>,
    waker: Arc<dyn Fn() + Send + Sync>,
    latest_search: Arc<AtomicU64>,
    latest_sizes: Arc<AtomicU64>,
    latest_largest: Arc<AtomicU64>,
    latest_tree: Arc<AtomicU64>,
    stop: CancelToken,
    crawled: bool,
    /// The index of a crawl running while `index` keeps answering.
    building: Option<Index>,
    /// Paths that changed since that crawl began.
    missed: BTreeSet<PathBuf>,
    saves: Saves,
    /// A scanned drive (or one being scanned).
    scan: Option<Scan>,
    scan_reported: Option<Instant>,
    /// Files changed since that report.
    scan_changed: bool,
    /// The last sizes answered from the scan, sent again as it goes on.
    shown_sizes: Option<(u64, PathBuf)>,
    /// A tree asked for while the scan is running.
    waiting_tree: Option<(u64, PathBuf)>,
    /// Where size jobs report (set when the service runs).
    internal: Option<Sender<Internal>>,
    size_job: Option<SizeJob>,
    next_job: u64,
    /// Totals of folders walked before (by path), shown while they are
    /// measured again.
    walk_cache: HashMap<PathBuf, u64>,
    /// Where watchers of walked folders send events.
    size_events: Option<Sender<notify::Result<notify::Event>>>,
    size_watch: Option<SizeWatch>,
}

impl Service {
    fn run(mut self, requests: &Receiver<Request>) {
        let (internal_tx, internal) = crossbeam_channel::unbounded();
        self.internal = Some(internal_tx);

        let (fs_tx, fs_events) = crossbeam_channel::unbounded::<notify::Result<notify::Event>>();
        let (size_tx, size_events) = crossbeam_channel::unbounded();
        self.size_events = Some(size_tx);
        let watcher = notify::recommended_watcher(move |e| {
            let _ = fs_tx.send(e);
        });
        let _watcher = match watcher {
            Ok(mut w) => {
                for root in &self.options.roots {
                    if let Err(err) = w.watch(root, RecursiveMode::Recursive) {
                        log::warn!("not watching {}: {err}", root.display());
                    }
                }
                Some(w)
            }
            Err(err) => {
                log::warn!("file watching unavailable: {err}");
                None
            }
        };

        // Watching already, so nothing is missed in between.
        self.begin();

        let mut changed: BTreeSet<PathBuf> = BTreeSet::new();
        let mut rescan = false;
        let mut flush_at: Option<Instant> = None;
        let tick = crossbeam_channel::tick(Duration::from_millis(100));
        loop {
            if self.stop.is_cancelled() {
                return;
            }
            // Wait first, so that only the work after it is timed.
            let mut wait = crossbeam_channel::Select::new();
            wait.recv(requests);
            wait.recv(&internal);
            wait.recv(&fs_events);
            wait.recv(&size_events);
            wait.recv(&tick);
            wait.ready();
            let woken = Instant::now();
            select! {
                recv(requests) -> r => match r {
                    Ok(request) => self.answer(request),
                    Err(_) => return,
                },
                recv(internal) -> m => match m {
                    Ok(Internal::Crawled(records)) => {
                        if let Some(building) = &mut self.building {
                            building.extend(records);
                        } else {
                            self.index.extend(records);
                            self.send(Response::Progress { records: self.index.len(), done: false });
                        }
                    }
                    Ok(Internal::Scan(id, message)) => self.scan_message(id, message),
                    Ok(Internal::CrawlDone(marks)) => self.crawl_done(marks),
                    Ok(Internal::CaughtUp { folders, marks }) => self.caught_up(folders, marks),
                    Ok(Internal::CantCatchUp) => {
                        log::info!("the change journal can't tell what changed: indexing again");
                        self.rebuild();
                    }
                    Ok(Internal::Listed { job, files, walk }) => self.listed(job, files, walk),
                    Ok(Internal::Walked { job, name, size }) => self.walked(job, name, size),
                    Err(_) => {}
                },
                recv(fs_events) -> e => {
                    match e {
                        Ok(Ok(event)) => {
                            rescan |= event.need_rescan();
                            changed.extend(event.paths.into_iter().filter(|p| !self.options.is_skipped(p)));
                        }
                        Ok(Err(err)) => log::warn!("watch error: {err}"),
                        Err(_) => {}
                    }
                    flush_at.get_or_insert_with(|| Instant::now() + DEBOUNCE);
                },
                recv(size_events) -> e => {
                    if let Ok(Ok(event)) = e {
                        self.walked_changed(&event);
                    }
                },
                recv(tick) -> _ => {}
            }
            let mut busy = Busy::since(woken, "a message");
            self.rewalk_if_due();
            self.follow_scan();
            busy.next("the scan");
            if flush_at.is_some_and(|t| Instant::now() >= t) && self.crawled {
                flush_at = None;
                if rescan && self.building.is_none() {
                    rescan = false;
                    self.rebuild();
                } else if rescan {
                    // Events were lost during a crawl: crawl again after it.
                    flush_at = Some(Instant::now() + DEBOUNCE);
                }
                self.apply_changes(std::mem::take(&mut changed));
            }
            busy.next("changed files");
            if changed.is_empty() {
                self.save_if_due();
            }
            busy.next("saving");
        }
    }

    /// Starts from the saved index when there is one, else with a crawl.
    fn begin(&mut self) {
        let start = Instant::now();
        let saved = self
            .options
            .cache
            .as_deref()
            .filter(|_| !self.saves.skip_loading)
            .and_then(|file| crate::save::load(file, &self.options));
        let Some((index, marks)) = saved else {
            self.start_crawl();
            return;
        };
        log::info!(
            "loaded {} saved records in {:?}",
            index.len(),
            start.elapsed()
        );
        self.index = index;
        self.crawled = true;
        self.send(Response::Progress {
            records: self.index.len(),
            done: true,
        });
        self.catch_up(marks);
    }

    /// Lists the folders that changed while Ferrite was not running, on a
    /// helper thread.
    fn catch_up(&self, marks: Vec<Mark>) {
        let Some(tx) = self.internal.clone() else {
            return;
        };
        let options = self.options.clone();
        let stop = self.stop.clone();
        let spawned = std::thread::Builder::new()
            .name("ferrite-catch-up".into())
            .spawn(move || {
                ferrite_core::priority::lower_current_thread();
                let _ = tx.send(changes_since(&marks, &options, &stop));
            });
        if let Err(err) = spawned {
            log::warn!("could not catch up with changes: {err}");
        }
    }

    /// Compares the changed folders' listings with the index.
    fn caught_up(&mut self, folders: Vec<(PathBuf, Option<Vec<Record>>)>, marks: Vec<Mark>) {
        let listed = folders.len();
        let ids: Vec<Option<u32>> = {
            let paths: Vec<&Path> = folders.iter().map(|(dir, _)| dir.as_path()).collect();
            self.index.find_all(&paths)
        };
        let children = self
            .index
            .children(&ids.iter().flatten().copied().collect());
        let mut gone = Vec::new();
        let mut fresh = Vec::new();
        let mut new_folders = BTreeSet::new();
        for ((dir, records), id) in folders.into_iter().zip(ids) {
            // An unknown folder is new; its parent changed too.
            let Some(id) = id else { continue };
            let Some(records) = records else {
                if !dir.exists() {
                    gone.push(dir);
                }
                continue;
            };
            let known = children.get(&id).map_or(&[][..], Vec::as_slice);
            let mut before: HashMap<&str, bool> = known
                .iter()
                .map(|&c| (self.index.name(c), self.index.is_dir(c)))
                .collect();
            for r in records {
                let was_dir = before.remove(r.name());
                if r.is_dir && was_dir != Some(true) {
                    if was_dir.is_some() {
                        gone.push(r.path_buf()); // it was a file
                    }
                    new_folders.insert(r.path_buf());
                } else {
                    fresh.push(r);
                }
            }
            gone.extend(before.keys().map(|name| dir.join(name)));
        }
        log::info!(
            "caught up: {listed} folders changed, {} entries gone, {} new folders",
            gone.len(),
            new_folders.len()
        );
        self.index.update(&gone, fresh);
        self.apply_changes(new_folders);
        self.send(Response::Progress {
            records: self.index.len(),
            done: true,
        });
        self.saves.dirty = true;
        self.saves.noted = Some((Instant::now(), marks));
        // Not again soon if the file is recent.
        let age = self
            .options
            .cache
            .as_deref()
            .and_then(|f| f.metadata().ok()?.modified().ok()?.elapsed().ok())
            .unwrap_or(SAVE_INTERVAL);
        self.saves.last = Instant::now().checked_sub(age);
    }

    /// Crawls into a new index while the current one keeps answering.
    fn rebuild(&mut self) {
        if self.building.is_none() {
            self.building = Some(Index::default());
            self.missed.clear();
            self.start_crawl();
        }
    }

    fn crawl_done(&mut self, marks: Vec<Mark>) {
        if let Some(built) = self.building.take() {
            self.index = built;
        }
        self.index.finish();
        self.crawled = true;
        let missed = std::mem::take(&mut self.missed);
        self.apply_changes(missed);
        self.send(Response::Progress {
            records: self.index.len(),
            done: true,
        });
        self.save(marks);
    }

    fn save_if_due(&mut self) {
        let due = self.options.cache.is_some()
            && self.saves.dirty
            && self.crawled
            && self.building.is_none()
            && self.saves.last.is_none_or(|t| t.elapsed() >= SAVE_INTERVAL);
        if !due {
            return;
        }
        match &self.saves.noted {
            None => self.saves.noted = Some((Instant::now(), marks_for(&self.options))),
            Some((since, _)) if since.elapsed() < SAVE_DELAY => {}
            Some(_) => {
                let marks = self.saves.noted.take().map(|n| n.1).unwrap_or_default();
                self.save(marks);
            }
        }
    }

    /// Writes a copy of the index on a helper thread.
    fn save(&mut self, marks: Vec<Mark>) {
        let Some(file) = self.options.cache.clone() else {
            return;
        };
        self.saves.dirty = false;
        self.saves.noted = None;
        self.saves.last = Some(Instant::now());
        let (index, options) = (self.index.clone(), self.options.clone());
        let spawned = std::thread::Builder::new()
            .name("ferrite-save-index".into())
            .spawn(move || {
                ferrite_core::priority::lower_current_thread();
                if let Err(err) = crate::save::save(&file, &options, &index, &marks) {
                    log::warn!("could not save the index: {err}");
                }
            });
        if let Err(err) = spawned {
            log::warn!("could not save the index: {err}");
        }
    }

    fn start_crawl(&self) {
        let Some(tx) = self.internal.clone() else {
            return;
        };
        let options = self.options.clone();
        let stop = self.stop.clone();
        let waker = Arc::clone(&self.waker);
        let spawned = std::thread::Builder::new()
            .name("ferrite-crawl".into())
            .spawn(move || {
                ferrite_core::priority::lower_current_thread();
                let marks = marks_for(&options);
                for root in &options.roots {
                    crawl::crawl(root, &options, &stop, |batch| {
                        let _ = tx.send(Internal::Crawled(batch));
                        waker();
                    });
                }
                let _ = tx.send(Internal::CrawlDone(marks));
            });
        if let Err(err) = spawned {
            log::warn!("could not start crawling: {err}");
        }
    }

    /// Re-reads each changed path: gone paths (and their contents) leave the
    /// index, new folders are crawled, the rest are refreshed.
    fn apply_changes(&mut self, changed: BTreeSet<PathBuf>) {
        if changed.is_empty() {
            return;
        }
        if self.building.is_some() {
            self.missed.extend(changed.iter().cloned());
        }
        self.saves.dirty = true;
        scan::refresh(&mut self.index, &self.options, &self.stop, &changed);
        self.send(Response::Progress {
            records: self.index.len(),
            done: true,
        });
    }

    fn start_scan(&mut self, root: PathBuf) {
        if let Some(scan) = self.scan.as_ref().filter(|s| s.status.root == root) {
            self.send(Response::Scan(Some(scan.status.clone())));
            return;
        }
        let Some(tx) = self.internal.clone() else {
            return;
        };
        self.next_job += 1;
        let id = self.next_job;
        // The scan answers for these from now on.
        self.release(&root);
        self.scan = Some(Scan::start(id, root, tx, move |m| Internal::Scan(id, m)));
        self.report_scan();
    }

    fn drop_scan(&mut self) {
        self.scan = None;
        self.shown_sizes = None;
        self.send(Response::Scan(None));
        self.answer_waiting_tree();
    }

    fn scan_message(&mut self, id: u64, message: scan::Message) {
        let Some(scan) = self.scan.as_mut().filter(|s| s.id == id) else {
            return;
        };
        let was_done = scan.status.done;
        scan.receive(message);
        if scan.status.done && !was_done {
            log::info!(
                "scanned {}: {} files, {} folders without access, in {:?}",
                scan.status.root.display(),
                scan.status.files,
                scan.status.denied,
                scan.status.elapsed
            );
            self.report_scan();
            self.answer_waiting_tree();
        }
    }

    fn answer_waiting_tree(&mut self) {
        if let Some((id, dir)) = self.waiting_tree.take() {
            self.tree(id, dir);
        }
    }

    /// Reports a running scan from time to time, and changes to a finished
    /// one.
    fn follow_scan(&mut self) {
        let Some(scan) = &mut self.scan else { return };
        self.scan_changed |= scan.apply_changes();
        let every = if scan.status.done {
            SCAN_CHANGES
        } else {
            SCAN_REPORT
        };
        if (self.scan_changed || !scan.status.done)
            && self.scan_reported.is_none_or(|at| at.elapsed() >= every)
        {
            self.report_scan();
        }
    }

    /// Sends the scan's progress, and the sizes on screen as it knows them.
    fn report_scan(&mut self) {
        let Some(scan) = &self.scan else { return };
        self.scan_reported = Some(Instant::now());
        self.scan_changed = false;
        self.send(Response::Scan(Some(scan.status.clone())));
        if let Some((id, dir)) = &self.shown_sizes
            && self.latest_sizes.load(Ordering::Relaxed) == *id
        {
            self.send_scanned_sizes(*id, dir);
        }
    }

    fn send_scanned_sizes(&self, id: u64, dir: &Path) {
        if let Some(scan) = &self.scan {
            let mut sizes = sizes::aggregate(dir, &scan.index);
            sizes.complete = scan.status.done;
            self.send(Response::Sizes { id, sizes });
        }
    }

    /// The scan, if it answers for `dir`.
    fn scan_of(&self, dir: &Path) -> Option<&Scan> {
        self.scan.as_ref().filter(|s| s.covers(dir))
    }

    /// The index that knows everything in `dir`, if one does.
    fn index_of(&self, dir: &Path) -> Option<&Index> {
        let scanned = self.scan_of(dir).map(|s| &s.index);
        scanned.or_else(|| (!self.options.is_skipped(&dir.join("x"))).then_some(&self.index))
    }

    fn answer(&mut self, request: Request) {
        match request {
            #[cfg(test)]
            Request::Crash => panic!("index bug"),
            Request::Search {
                id,
                query,
                limit,
                only,
            } => {
                // Skip searches already replaced by a newer one.
                if self.latest_search.load(Ordering::Relaxed) != id {
                    return;
                }
                let start = Instant::now();
                let mut query = Query::parse(&query);
                query.only = only;
                let latest = &self.latest_search;
                let superseded = || latest.load(Ordering::Relaxed) != id;
                let Some(result) = self.index.search(&query, now_secs(), limit, &superseded) else {
                    return;
                };
                let hits = result
                    .hits
                    .iter()
                    .filter_map(|h| {
                        let matched = if query.text.is_empty() {
                            Vec::new()
                        } else {
                            self.index.match_indices(&query, h.id)
                        };
                        self.index.get(h.id).map(|r| found(&r, matched))
                    })
                    .collect();
                let elapsed = start.elapsed();
                log::debug!(
                    "search {:?}: {} of {} records in {elapsed:?}",
                    query.text,
                    result.total,
                    self.index.len()
                );
                self.send(Response::Search {
                    id,
                    hits,
                    total: result.total,
                    elapsed,
                });
            }
            Request::Recent { id, since, limit } => {
                let files = self
                    .index
                    .recent_files(since, limit)
                    .into_iter()
                    .filter_map(|i| self.index.get(i).map(|r| found(&r, Vec::new())))
                    .collect();
                self.send(Response::Recent { id, files });
            }
            Request::Sizes { id, dir } => self.sizes(id, dir),
            Request::Release { root } => self.release(&root),
            Request::Types { id, dir } => {
                let index = self.index_of(&dir);
                let covered = index.is_some();
                let types = index.map_or_else(Vec::new, |i| sizes::by_extension(&dir, i));
                self.send(Response::Types {
                    id,
                    dir,
                    types,
                    covered,
                });
            }
            Request::Tree { id, dir } => self.tree(id, dir),
            Request::Scan { root } => self.start_scan(root),
            Request::CancelScan => {
                if self.scan.as_ref().is_some_and(|s| !s.status.done) {
                    self.drop_scan();
                }
            }
            Request::Largest {
                id,
                dir,
                query,
                limit,
                only,
            } => {
                let mut query = Query::parse(&query);
                query.only = only;
                self.largest(id, dir, query, limit);
            }
        }
    }

    /// Copies the file list out of the index, then builds the tree on a
    /// helper thread, which also walks what the index does not cover: the
    /// skipped child folders, or all of `dir` (as [`Self::sizes`] does).
    fn tree(&mut self, id: u64, dir: PathBuf) {
        if self.latest_tree.load(Ordering::Relaxed) != id {
            return;
        }
        if self.scan_of(&dir).is_some_and(|s| !s.status.done) {
            self.waiting_tree = Some((id, dir));
            return;
        }
        let start = Instant::now();
        let scanned = self.scan_of(&dir).is_some();
        let unread = self.scan_of(&dir).and_then(|s| s.unread(&dir));
        let known = self.index_of(&dir).map(|index| sizes::subtree(&dir, index));
        let options = self.options.clone();
        let latest = Arc::clone(&self.latest_tree);
        let stop = self.stop.clone();
        let (responses, waker) = (self.responses.clone(), Arc::clone(&self.waker));
        let spawned = std::thread::Builder::new()
            .name("ferrite-tree".into())
            .spawn(move || {
                ferrite_core::priority::lower_current_thread();
                let cancelled = || latest.load(Ordering::Relaxed) != id || stop.is_cancelled();
                let mut walked = known.is_none();
                let tree = if let Some(known) = known {
                    let mut children = known.into_nodes();
                    children.extend(unread);
                    let on_disk = if scanned {
                        Vec::new() // the scan skipped nothing
                    } else {
                        sizes::list_children(&dir).1
                    };
                    for name in on_disk {
                        let path = dir.join(&name);
                        if !options.is_skipped(&path.join("x")) {
                            continue;
                        }
                        walked = true;
                        let Some(node) = sizes::walk_tree(&path, &name, &cancelled) else {
                            return;
                        };
                        children.retain(|c| *c.name != *name);
                        children.push(node);
                    }
                    Some(Node::folder("", children))
                } else {
                    sizes::walk_tree(&dir, "", &cancelled)
                };
                let Some(mut tree) = tree.filter(|_| !cancelled()) else {
                    return;
                };
                tree.prune();
                let response = Response::Tree {
                    id,
                    dir,
                    tree: Arc::new(tree),
                    elapsed: start.elapsed(),
                    walked,
                };
                if responses.send(response).is_ok() {
                    waker();
                }
            });
        if let Err(err) = spawned {
            log::warn!("could not start a size tree job: {err}");
        }
    }

    /// From the index when it covers `dir`; otherwise a walk on a helper
    /// thread.
    fn largest(&mut self, id: u64, dir: PathBuf, query: Query, limit: usize) {
        if self.latest_largest.load(Ordering::Relaxed) != id {
            return;
        }
        let start = Instant::now();
        if let Some(index) = self.index_of(&dir) {
            let files = index
                .largest(&dir, &query, now_secs(), limit)
                .into_iter()
                .filter_map(|i| index.get(i).map(|r| found(&r, Vec::new())))
                .collect();
            let elapsed = start.elapsed();
            self.send(Response::Largest {
                id,
                files,
                elapsed,
                walked: false,
            });
            return;
        }
        let latest = Arc::clone(&self.latest_largest);
        let (responses, waker) = (self.responses.clone(), Arc::clone(&self.waker));
        let stop = self.stop.clone();
        let spawned = std::thread::Builder::new()
            .name("ferrite-largest".into())
            .spawn(move || {
                ferrite_core::priority::lower_current_thread();
                let cancelled = || latest.load(Ordering::Relaxed) != id || stop.is_cancelled();
                let Some(records) =
                    sizes::walk_largest(&dir, &query, now_secs(), limit, &cancelled)
                else {
                    return;
                };
                let files = records.iter().map(|r| found(r, Vec::new())).collect();
                let elapsed = start.elapsed();
                let response = Response::Largest {
                    id,
                    files,
                    elapsed,
                    walked: true,
                };
                if responses.send(response).is_ok() {
                    waker();
                }
            });
        if let Err(err) = spawned {
            log::warn!("could not start a largest-files walk: {err}");
        }
    }

    /// Sends what the index knows at once, then walks (on a helper thread,
    /// child folders in parallel) the folders it skips, such as
    /// `node_modules`, or everything when `dir` is outside the indexed
    /// roots. Each finished folder is sent as an update. A repeat request
    /// for the folder being measured keeps the running walk.
    /// Drops the size job and watcher when they are under `root`.
    fn release(&mut self, root: &Path) {
        if self
            .size_watch
            .as_ref()
            .is_some_and(|w| w.dir.starts_with(root))
        {
            self.size_watch = None;
        }
        if self
            .scan
            .as_ref()
            .is_some_and(|s| s.status.root.starts_with(root))
        {
            self.drop_scan();
        }
        if self
            .size_job
            .as_ref()
            .is_some_and(|j| j.sizes.dir.starts_with(root))
        {
            self.size_job = None;
        }
    }

    fn sizes(&mut self, id: u64, dir: PathBuf) {
        if self.latest_sizes.load(Ordering::Relaxed) != id {
            return;
        }
        self.shown_sizes = None;
        if self.scan_of(&dir).is_some() {
            self.size_job = None;
            self.size_watch = None;
            self.send_scanned_sizes(id, &dir);
            self.shown_sizes = Some((id, dir));
            return;
        }
        let covered = !self.options.is_skipped(&dir.join("x"));
        let known = if covered {
            sizes::aggregate(&dir, &self.index)
        } else {
            DirSizes {
                dir: dir.clone(),
                ..DirSizes::default()
            }
        };
        if let Some(job) = &mut self.size_job
            && job.sizes.dir == dir
        {
            job.id.store(id, Ordering::Relaxed);
            // Fresh index totals, with what the walk found on top.
            let mut sizes = known;
            for (name, size) in &job.sizes.children {
                if job.walked.contains_key(name) || job.sizes.measuring.contains(name) {
                    sizes.children.insert(name.clone(), *size);
                } else if !covered {
                    sizes.children.entry(name.clone()).or_insert(*size);
                }
            }
            sizes.measuring = std::mem::take(&mut job.sizes.measuring);
            sizes.complete = job.sizes.complete;
            job.sizes = sizes;
            self.send_sizes();
            return;
        }
        self.next_job += 1;
        let job = self.next_job;
        let job_id = Arc::new(AtomicU64::new(id));
        self.size_job = Some(SizeJob {
            job,
            id: Arc::clone(&job_id),
            sizes: known,
            walked: HashMap::new(),
            covered,
        });
        if covered {
            self.send_sizes(); // the index's part, right away
        }
        let Some(internal) = self.internal.clone() else {
            return;
        };
        let options = self.options.clone();
        let latest = Arc::clone(&self.latest_sizes);
        let stop = self.stop.clone();
        let spawned = std::thread::Builder::new()
            .name("ferrite-sizes".into())
            .spawn(move || {
                use rayon::prelude::*;
                ferrite_core::priority::lower_current_thread();
                let cancelled = || {
                    latest.load(Ordering::Relaxed) != job_id.load(Ordering::Relaxed)
                        || stop.is_cancelled()
                };
                let (files, dirs) = sizes::list_children(&dir);
                let walk: Vec<String> = dirs
                    .into_iter()
                    .filter(|name| !covered || options.is_skipped(&dir.join(name).join("x")))
                    .collect();
                let listed = Internal::Listed {
                    job,
                    files,
                    walk: walk.clone(),
                };
                if internal.send(listed).is_err() {
                    return;
                }
                crate::pool::for_path(&dir).install(|| {
                    walk.par_iter().for_each(|name| {
                        if let Some(size) = sizes::walk_total(&dir.join(name), &cancelled) {
                            let name = name.clone();
                            let _ = internal.send(Internal::Walked { job, name, size });
                        }
                    });
                });
            });
        if let Err(err) = spawned {
            log::warn!("could not start a size job: {err}");
        }
    }

    /// Watches what the current size job walks: the whole folder when it is
    /// outside the index, else the skipped child folders it walks.
    fn watch_walked(&mut self, walk: &[String]) {
        let Some(job) = &self.size_job else { return };
        let dir = job.sizes.dir.clone();
        if self.size_watch.as_ref().is_some_and(|w| w.dir == dir) {
            return;
        }
        self.size_watch = None;
        if job.covered && walk.is_empty() {
            return;
        }
        let Some(tx) = self.size_events.clone() else {
            return;
        };
        let mut watcher = match notify::recommended_watcher(move |e| {
            let _ = tx.send(e);
        }) {
            Ok(w) => w,
            Err(err) => {
                log::warn!("not watching sizes in {}: {err}", dir.display());
                return;
            }
        };
        // Linux watches one folder per inotify watch: only the top level.
        let mode = if cfg!(target_os = "linux") {
            RecursiveMode::NonRecursive
        } else {
            RecursiveMode::Recursive
        };
        let targets: Vec<PathBuf> = if job.covered {
            walk.iter().map(|name| dir.join(name)).collect()
        } else {
            vec![dir.clone()]
        };
        for target in targets {
            if let Err(err) = watcher.watch(&target, mode) {
                log::debug!("not watching {}: {err}", target.display());
            }
        }
        self.size_watch = Some(SizeWatch {
            dir,
            _watcher: watcher,
            due: None,
            last: Instant::now(),
        });
    }

    /// A change in a walked folder: measure again soon.
    fn walked_changed(&mut self, event: &notify::Event) {
        let Some(job) = &self.size_job else { return };
        let Some(watch) = &mut self.size_watch else {
            return;
        };
        let relevant = event
            .paths
            .iter()
            .any(|p| p.starts_with(&watch.dir) && (!job.covered || self.options.is_skipped(p)));
        if relevant && !event.kind.is_access() {
            watch.due = Some(Instant::now() + REWALK_DEBOUNCE);
        }
    }

    /// Measures the current folder again once changes have settled.
    fn rewalk_if_due(&mut self) {
        let Some(watch) = &mut self.size_watch else {
            return;
        };
        let now = Instant::now();
        let ready = watch
            .due
            .is_some_and(|due| now >= due && now >= watch.last + REWALK_INTERVAL);
        if !ready {
            return;
        }
        watch.due = None;
        watch.last = now;
        let Some(job) = self.size_job.take() else {
            return;
        };
        let id = job.id.load(Ordering::Relaxed);
        self.sizes(id, job.sizes.dir);
    }

    /// The running job for `job`, if it is still the current one.
    fn size_job(&mut self, job: u64) -> Option<&mut SizeJob> {
        self.size_job.as_mut().filter(|j| j.job == job)
    }

    fn listed(&mut self, job: u64, files: Vec<(String, u64)>, walk: Vec<String>) {
        let cache = &self.walk_cache;
        let Some(running) = self.size_job.as_mut().filter(|j| j.job == job) else {
            return;
        };
        let walk_names = walk.clone();
        let sizes = &mut running.sizes;
        if !running.covered {
            for (name, size) in files {
                sizes.children.entry(name).or_insert(size);
            }
        }
        for name in walk {
            if let Some(&size) = cache.get(&sizes.dir.join(&name)) {
                sizes.children.insert(name.clone(), size);
            }
            sizes.measuring.insert(name);
        }
        sizes.complete = sizes.measuring.is_empty();
        self.send_sizes();
        self.watch_walked(&walk_names);
    }

    fn walked(&mut self, job: u64, name: String, size: u64) {
        let Some(running) = self.size_job(job) else {
            return;
        };
        let path = running.sizes.dir.join(&name);
        running.sizes.measuring.remove(&name);
        running.sizes.children.insert(name.clone(), size);
        running.sizes.complete = running.sizes.measuring.is_empty();
        running.walked.insert(name, size);
        if self.walk_cache.len() >= MAX_CACHED_WALKS {
            self.walk_cache.clear();
        }
        self.walk_cache.insert(path, size);
        self.send_sizes();
    }

    /// Sends the running job's sizes as they stand.
    fn send_sizes(&self) {
        if let Some(job) = &self.size_job {
            let id = job.id.load(Ordering::Relaxed);
            let sizes = job.sizes.clone();
            self.send(Response::Sizes { id, sizes });
        }
    }

    fn send(&self, response: Response) {
        if self.responses.send(response).is_ok() {
            (self.waker)();
        }
    }
}

/// The journal position of every root's drive. Nothing if any root has none
/// (then the next start has to crawl) or the index is not saved.
fn marks_for(options: &CrawlOptions) -> Vec<Mark> {
    let mut marks: Vec<Mark> = Vec::new();
    if options.cache.is_none() {
        return marks;
    }
    for root in &options.roots {
        let Some(mark) = change_journal::mark(root) else {
            return Vec::new();
        };
        if !marks.iter().any(|m| m.drive == mark.drive) {
            marks.push(mark);
        }
    }
    marks
}

/// Lists every indexed folder that changed since `marks`.
fn changes_since(marks: &[Mark], options: &CrawlOptions, stop: &CancelToken) -> Internal {
    use rayon::prelude::*;
    let now = marks_for(options);
    if marks.is_empty() || now.len() != marks.len() {
        return Internal::CantCatchUp;
    }
    let mut changed = Vec::new();
    for mark in marks {
        match change_journal::changed_folders(mark) {
            Some(folders) => changed.extend(folders),
            None => return Internal::CantCatchUp,
        }
    }
    changed.retain(|dir| !options.is_skipped(&dir.join("x")));
    let folders = crate::pool::background().install(|| {
        changed
            .into_par_iter()
            .filter(|_| !stop.is_cancelled())
            .map(|dir| {
                let records = crawl::list(&dir);
                (dir, records)
            })
            .collect()
    });
    Internal::CaughtUp {
        folders,
        marks: now,
    }
}

fn found(r: &Record, matched: Vec<u32>) -> Found {
    Found {
        path: r.path_buf(),
        name: r.name().to_owned(),
        parent: r.parent().to_owned(),
        is_dir: r.is_dir,
        size: r.size,
        modified: r.modified,
        matched,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn wait_for(handle: &IndexHandle, mut f: impl FnMut(&Response) -> bool) -> Response {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            assert!(Instant::now() < deadline, "timed out");
            if let Some(r) = handle.recv_timeout(Duration::from_millis(100))
                && f(&r)
            {
                return r;
            }
        }
    }

    fn search(handle: &mut IndexHandle, q: &str) -> Vec<String> {
        let id = handle.search(q, 50);
        match wait_for(
            handle,
            |r| matches!(r, Response::Search { id: i, .. } if *i == id),
        ) {
            Response::Search { hits, .. } => hits.into_iter().map(|h| h.name).collect(),
            _ => unreachable!(),
        }
    }

    #[test]
    fn a_crashed_service_starts_again_and_answers() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("report.pdf"), "pdf").unwrap();
        let mut handle =
            IndexHandle::start(CrawlOptions::new(vec![tmp.path().to_path_buf()]), || {});
        wait_for(&handle, |r| {
            matches!(r, Response::Progress { done: true, .. })
        });
        handle.tx.send(Request::Crash).unwrap();
        // The new service reports it starts over, crawls again, then answers.
        wait_for(&handle, |r| {
            matches!(
                r,
                Response::Progress {
                    records: 0,
                    done: false
                }
            )
        });
        wait_for(&handle, |r| {
            matches!(r, Response::Progress { done: true, .. })
        });
        assert_eq!(search(&mut handle, "report"), ["report.pdf"]);
    }

    #[test]
    fn crawls_searches_and_follows_changes() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("docs")).unwrap();
        fs::write(tmp.path().join("docs/report.pdf"), "pdf").unwrap();
        let mut handle =
            IndexHandle::start(CrawlOptions::new(vec![tmp.path().to_path_buf()]), || {});
        wait_for(&handle, |r| {
            matches!(r, Response::Progress { done: true, .. })
        });
        assert_eq!(search(&mut handle, "report"), ["report.pdf"]);

        fs::write(tmp.path().join("docs/budget.xlsx"), "x").unwrap();
        fs::create_dir_all(tmp.path().join("new/inner")).unwrap();
        fs::write(tmp.path().join("new/inner/deep-note.md"), "x").unwrap();
        fs::remove_file(tmp.path().join("docs/report.pdf")).unwrap();
        // Watcher events arrive asynchronously; poll until applied.
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let budget = search(&mut handle, "budget");
            let deep = search(&mut handle, "deep-note");
            let report = search(&mut handle, "report.pdf");
            if budget == ["budget.xlsx"] && deep == ["deep-note.md"] && report.is_empty() {
                break;
            }
            assert!(Instant::now() < deadline, "{budget:?} {deep:?} {report:?}");
            std::thread::sleep(Duration::from_millis(100));
        }

        let id = handle.recent(0, 10);
        let Response::Recent { files, .. } = wait_for(
            &handle,
            |r| matches!(r, Response::Recent { id: i, .. } if *i == id),
        ) else {
            unreachable!()
        };
        assert!(files.iter().all(|f| !f.is_dir));
        assert_eq!(files.len(), 2);
    }

    #[test]
    fn sizes_outside_the_index_stay_live() {
        let roots = tempfile::tempdir().unwrap();
        let mut handle =
            IndexHandle::start(CrawlOptions::new(vec![roots.path().to_path_buf()]), || {});
        wait_for(&handle, |r| {
            matches!(r, Response::Progress { done: true, .. })
        });
        let other = tempfile::tempdir().unwrap();
        fs::create_dir_all(other.path().join("x/deep")).unwrap();
        fs::write(other.path().join("x/deep/f"), [0u8; 9]).unwrap();
        let id = handle.sizes(other.path());
        wait_for(
            &handle,
            |r| matches!(r, Response::Sizes { id: i, sizes } if *i == id && sizes.complete),
        );
        // A change inside is measured again without a new request.
        std::thread::sleep(Duration::from_millis(200));
        let changed = if cfg!(target_os = "linux") {
            other.path().join("new") // only the top level is watched there
        } else {
            other.path().join("x/deep/g")
        };
        fs::write(&changed, [0u8; 20]).unwrap();
        let expect = if cfg!(target_os = "linux") {
            ("new", 20)
        } else {
            ("x", 29)
        };
        wait_for(&handle, |r| {
            matches!(r, Response::Sizes { id: i, sizes }
                if *i == id && sizes.complete && sizes.get(expect.0) == Some(expect.1))
        });
    }

    #[test]
    fn released_folders_are_no_longer_watched() {
        let roots = tempfile::tempdir().unwrap();
        let mut handle =
            IndexHandle::start(CrawlOptions::new(vec![roots.path().to_path_buf()]), || {});
        wait_for(&handle, |r| {
            matches!(r, Response::Progress { done: true, .. })
        });
        let other = tempfile::tempdir().unwrap();
        fs::create_dir_all(other.path().join("x")).unwrap();
        let id = handle.sizes(other.path());
        wait_for(
            &handle,
            |r| matches!(r, Response::Sizes { id: i, sizes } if *i == id && sizes.complete),
        );
        handle.release(other.path());
        std::thread::sleep(Duration::from_millis(200));
        fs::write(other.path().join("x/f"), [0u8; 5]).unwrap();
        let deadline = Instant::now() + Duration::from_millis(1200);
        while Instant::now() < deadline {
            if let Some(Response::Sizes { .. }) = handle.recv_timeout(Duration::from_millis(100)) {
                panic!("a released folder was measured again");
            }
        }
    }

    #[test]
    fn a_saved_index_answers_at_once_and_catches_up() {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let root = root.to_string_lossy();
        let root = PathBuf::from(root.strip_prefix(r"\\?\").unwrap_or(&root)).join("home");
        fs::create_dir_all(root.join("docs/old")).unwrap();
        fs::write(root.join("docs/report.pdf"), "pdf").unwrap();
        fs::write(root.join("docs/old/letter.txt"), "x").unwrap();
        fs::write(root.join("swap"), "a file at first").unwrap();
        let file = tmp.path().join("index.bin");
        let start = || {
            let options = CrawlOptions::new(vec![root.clone()]).cached_in(Some(file.clone()));
            let handle = IndexHandle::start(options, || {});
            wait_for(&handle, |r| {
                matches!(r, Response::Progress { done: true, .. })
            });
            handle
        };
        let mut first = start();
        assert_eq!(search(&mut first, "report"), ["report.pdf"]);
        let deadline = Instant::now() + Duration::from_secs(20);
        while !file.exists() {
            assert!(Instant::now() < deadline, "not saved");
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(first);
        std::thread::sleep(Duration::from_millis(300)); // its watcher ends

        // Changes nobody watches.
        fs::write(root.join("docs/budget.xlsx"), "x").unwrap();
        fs::create_dir_all(root.join("new/inner")).unwrap();
        fs::write(root.join("new/inner/deep-note.md"), "x").unwrap();
        fs::remove_dir_all(root.join("docs/old")).unwrap();
        fs::remove_file(root.join("swap")).unwrap();
        fs::create_dir(root.join("swap")).unwrap();
        fs::write(root.join("swap/within.txt"), "x").unwrap();

        let mut second = start();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let budget = search(&mut second, "budget");
            let deep = search(&mut second, "deep-note");
            let letter = search(&mut second, "letter");
            assert_eq!(search(&mut second, "report"), ["report.pdf"]);
            let within = search(&mut second, "within");
            if budget == ["budget.xlsx"]
                && deep == ["deep-note.md"]
                && letter.is_empty()
                && within == ["within.txt"]
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "{budget:?} {deep:?} {letter:?} {within:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn a_scan_answers_for_everything_on_the_drive() {
        let roots = tempfile::tempdir().unwrap();
        let drive = tempfile::tempdir().unwrap();
        // `target` is a folder the normal index would skip.
        fs::create_dir_all(drive.path().join("target/deep")).unwrap();
        fs::write(drive.path().join("target/deep/big.iso"), [0u8; 900]).unwrap();
        fs::write(drive.path().join("small.txt"), [0u8; 10]).unwrap();
        let options = CrawlOptions::new(vec![roots.path().to_path_buf()]);
        let mut handle = IndexHandle::start(options, || {});
        wait_for(&handle, |r| {
            matches!(r, Response::Progress { done: true, .. })
        });
        handle.scan(drive.path());
        // Asked for while scanning: answered when the scan is done.
        let tree_id = handle.tree(drive.path());
        let mut status = None;
        let tree = wait_for(&handle, |r| {
            if let Response::Scan(Some(s)) = r {
                status = Some(s.clone());
            }
            matches!(r, Response::Tree { id, .. } if *id == tree_id)
        });
        let status = status.unwrap();
        assert!(status.done);
        assert_eq!((status.files, status.bytes, status.denied), (2, 910, 0));
        let Response::Tree { tree, walked, .. } = tree else {
            unreachable!()
        };
        assert_eq!((tree.size, walked), (910, false));

        let deep = drive.path().join("target");
        let id = handle.largest(&deep, "", 5, None);
        let Response::Largest { files, walked, .. } = wait_for(
            &handle,
            |r| matches!(r, Response::Largest { id: i, .. } if *i == id),
        ) else {
            unreachable!()
        };
        assert_eq!((files[0].name.as_str(), walked), ("big.iso", false));

        let id = handle.sizes(&deep);
        let has = |r: &Response, size| matches!(r, Response::Sizes { id: i, sizes } if *i == id && sizes.complete && sizes.get("deep") == Some(size));
        wait_for(&handle, |r| has(r, 900));
        if cfg!(not(target_os = "linux")) {
            // It follows changes without being asked again.
            fs::write(drive.path().join("target/deep/more"), [0u8; 50]).unwrap();
            wait_for(&handle, |r| has(r, 950));
        }
        handle.cancel_scan(); // finished, so it stays
        handle.release(drive.path());
        wait_for(&handle, |r| matches!(r, Response::Scan(None)));
    }

    #[test]
    fn trees_join_the_index_with_walked_folders() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("src/deep")).unwrap();
        fs::write(tmp.path().join("src/deep/a.rs"), [0u8; 30]).unwrap();
        fs::create_dir_all(tmp.path().join("node_modules/pkg")).unwrap();
        fs::write(tmp.path().join("node_modules/pkg/i.js"), [0u8; 70]).unwrap();
        let options = CrawlOptions::new(vec![tmp.path().to_path_buf()]);
        let mut handle = IndexHandle::start(options, || {});
        wait_for(&handle, |r| {
            matches!(r, Response::Progress { done: true, .. })
        });
        let mut ask = |dir: &Path| {
            let id = handle.tree(dir);
            match wait_for(
                &handle,
                |r| matches!(r, Response::Tree { id: i, .. } if *i == id),
            ) {
                Response::Tree { tree, walked, .. } => (tree, walked),
                _ => unreachable!(),
            }
        };
        let (tree, walked) = ask(tmp.path());
        assert!(walked);
        assert_eq!(tree.size, 100);
        assert_eq!(&*tree.children[0].name, "node_modules");
        assert_eq!(&*tree.children[0].children[0].children[0].name, "i.js");
        assert_eq!(tree.children[1].children[0].size, 30);
        // All in the index, and all outside it.
        let (tree, walked) = ask(&tmp.path().join("src"));
        assert!(!walked);
        assert_eq!(&*tree.children[0].children[0].name, "a.rs");
        let (tree, walked) = ask(&tmp.path().join("node_modules"));
        assert_eq!((tree.size, walked), (70, true));
    }

    #[test]
    fn sizes_come_from_the_index_and_skipped_folders() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("docs/deep")).unwrap();
        fs::write(tmp.path().join("docs/deep/a.bin"), [0u8; 400]).unwrap();
        fs::write(tmp.path().join("docs/b.bin"), [0u8; 100]).unwrap();
        fs::create_dir_all(tmp.path().join("node_modules/pkg")).unwrap();
        fs::write(tmp.path().join("node_modules/pkg/i.js"), [0u8; 70]).unwrap();
        fs::write(tmp.path().join("top.txt"), [0u8; 3]).unwrap();
        let mut handle =
            IndexHandle::start(CrawlOptions::new(vec![tmp.path().to_path_buf()]), || {});
        wait_for(&handle, |r| {
            matches!(r, Response::Progress { done: true, .. })
        });
        // The index's part comes first, then the walked folder.
        let id = handle.sizes(tmp.path());
        let Response::Sizes { sizes: first, .. } = wait_for(
            &handle,
            |r| matches!(r, Response::Sizes { id: i, .. } if *i == id),
        ) else {
            unreachable!()
        };
        assert_eq!(first.get("docs"), Some(500));
        assert!(!first.complete);
        let complete = |handle: &IndexHandle, id: u64| {
            let Response::Sizes { sizes, .. } = wait_for(
                handle,
                |r| matches!(r, Response::Sizes { id: i, sizes } if *i == id && sizes.complete),
            ) else {
                unreachable!()
            };
            sizes
        };
        let sizes = complete(&handle, id);
        assert_eq!(sizes.get("docs"), Some(500));
        assert_eq!(sizes.get("node_modules"), Some(70), "walked from disk");
        assert_eq!(sizes.get("top.txt"), Some(3));
        assert!(sizes.measuring.is_empty());

        // Asking again for the same folder answers from the finished job.
        let again = handle.sizes(tmp.path());
        assert_eq!(complete(&handle, again), sizes);

        // Outside the indexed roots, everything is walked.
        let other = tempfile::tempdir().unwrap();
        fs::create_dir(other.path().join("x")).unwrap();
        fs::write(other.path().join("x/f"), [0u8; 9]).unwrap();
        fs::write(other.path().join("g"), [0u8; 4]).unwrap();
        let id = handle.sizes(other.path());
        let sizes = complete(&handle, id);
        assert_eq!(sizes.get("x"), Some(9));
        assert_eq!(sizes.get("g"), Some(4));

        // Going back shows the earlier total while measuring again.
        fs::write(tmp.path().join("node_modules/pkg/j.js"), [0u8; 30]).unwrap();
        let id = handle.sizes(tmp.path());
        let Response::Sizes { sizes, .. } = wait_for(
            &handle,
            |r| matches!(r, Response::Sizes { id: i, sizes } if *i == id && !sizes.measuring.is_empty()),
        ) else {
            unreachable!()
        };
        assert_eq!(sizes.get("node_modules"), Some(70), "provisional");
        assert_eq!(complete(&handle, id).get("node_modules"), Some(100));
    }

    #[test]
    fn largest_files_from_the_index_or_a_walk() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("docs/deep")).unwrap();
        fs::write(tmp.path().join("docs/deep/a.bin"), [0u8; 400]).unwrap();
        fs::write(tmp.path().join("docs/b.txt"), [0u8; 100]).unwrap();
        fs::write(tmp.path().join("top.txt"), [0u8; 3]).unwrap();
        let mut handle =
            IndexHandle::start(CrawlOptions::new(vec![tmp.path().to_path_buf()]), || {});
        wait_for(&handle, |r| {
            matches!(r, Response::Progress { done: true, .. })
        });
        let largest = |handle: &mut IndexHandle, dir: &Path, q: &str| {
            let id = handle.largest(dir, q, 10, None);
            let Response::Largest { files, walked, .. } = wait_for(
                handle,
                |r| matches!(r, Response::Largest { id: i, .. } if *i == id),
            ) else {
                unreachable!()
            };
            let names: Vec<_> = files.into_iter().map(|f| (f.name, f.size)).collect();
            (names, walked)
        };
        let (names, walked) = largest(&mut handle, tmp.path(), "");
        assert!(!walked);
        assert_eq!(
            names,
            [
                ("a.bin".into(), 400),
                ("b.txt".into(), 100),
                ("top.txt".into(), 3)
            ]
        );
        let (names, _) = largest(&mut handle, tmp.path(), "ext:txt");
        assert_eq!(names, [("b.txt".into(), 100), ("top.txt".into(), 3)]);

        let id = handle.types(tmp.path());
        let Response::Types { types, covered, .. } = wait_for(
            &handle,
            |r| matches!(r, Response::Types { id: i, .. } if *i == id),
        ) else {
            unreachable!()
        };
        assert!(covered);
        let keys: Vec<_> = types
            .iter()
            .map(|t| (t.key.as_str(), t.size, t.files))
            .collect();
        assert_eq!(keys, [("bin", 400, 1), ("txt", 103, 2)]);

        // Outside the indexed roots, the folder is walked.
        let other = tempfile::tempdir().unwrap();
        fs::create_dir(other.path().join("x")).unwrap();
        fs::write(other.path().join("x/f"), [0u8; 9]).unwrap();
        fs::write(other.path().join("g"), [0u8; 4]).unwrap();
        let (names, walked) = largest(&mut handle, other.path(), "");
        assert!(walked);
        assert_eq!(names, [("f".into(), 9), ("g".into(), 4)]);
    }
}
