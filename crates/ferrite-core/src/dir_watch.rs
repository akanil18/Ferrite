//! Watches the folders on screen (not recursively) and reports which of
//! them changed, so open listings follow changes made by other programs.
//!
//! The watcher lives on its own thread: adding a watch can block on a slow
//! network share, and events are batched there (a folder is reported at most
//! once per [`QUIET`] window while changes keep coming, and at least every
//! [`MAX_DELAY`]), so a burst of a thousand renames costs one re-listing.

use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};

/// Report a folder once no change came for this long...
pub const QUIET: Duration = Duration::from_millis(120);
/// ...or once it has waited this long, even while changes keep coming.
pub const MAX_DELAY: Duration = Duration::from_millis(400);

enum Msg {
    /// The folders to watch from now on.
    Set(BTreeSet<PathBuf>),
    Event(notify::Result<notify::Event>),
}

pub struct DirWatcher {
    tx: Sender<Msg>,
    rx: Receiver<PathBuf>,
    /// The last set sent to the thread (to skip sending the same set again).
    current: BTreeSet<PathBuf>,
}

impl DirWatcher {
    /// Starts the watcher thread. `waker` runs whenever changed folders are
    /// ready to be collected with [`DirWatcher::changed`].
    pub fn start(waker: Arc<dyn Fn() + Send + Sync>) -> Result<Self, String> {
        let (tx, msgs) = crossbeam_channel::unbounded::<Msg>();
        let (out, rx) = crossbeam_channel::unbounded();
        let events = tx.clone();
        let watcher = notify::recommended_watcher(move |e| {
            let _ = events.send(Msg::Event(e));
        })
        .map_err(|e| e.to_string())?;
        std::thread::Builder::new()
            .name("ferrite-dir-watch".into())
            .spawn(move || run(watcher, &msgs, &out, &*waker))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            tx,
            rx,
            current: BTreeSet::new(),
        })
    }

    /// Watches exactly `dirs` (cheap when the set did not change).
    pub fn set_dirs(&mut self, dirs: BTreeSet<PathBuf>) {
        if dirs != self.current {
            self.current = dirs.clone();
            let _ = self.tx.send(Msg::Set(dirs));
        }
    }

    /// The folders currently asked to be watched.
    pub fn watched(&self) -> &BTreeSet<PathBuf> {
        &self.current
    }

    /// Folders that changed since the last call.
    pub fn changed(&self) -> HashSet<PathBuf> {
        self.rx.try_iter().collect()
    }

    /// For tests and tools, never the UI.
    pub fn recv_timeout(&self, timeout: Duration) -> Option<PathBuf> {
        self.rx.recv_timeout(timeout).ok()
    }
}

/// Changed folders waiting to be reported: first and last change time.
#[derive(Default)]
struct Pending {
    dirs: Vec<(PathBuf, Instant, Instant)>,
}

impl Pending {
    fn add(&mut self, dir: PathBuf, now: Instant) {
        match self.dirs.iter_mut().find(|(d, ..)| *d == dir) {
            Some((_, _, last)) => *last = now,
            None => self.dirs.push((dir, now, now)),
        }
    }

    /// Removes and returns the folders that are due at `now`.
    fn due(&mut self, now: Instant) -> Vec<PathBuf> {
        let (due, wait): (Vec<_>, Vec<_>) = self.dirs.drain(..).partition(|(_, first, last)| {
            now.duration_since(*last) >= QUIET || now.duration_since(*first) >= MAX_DELAY
        });
        self.dirs = wait;
        due.into_iter().map(|(d, ..)| d).collect()
    }

    /// How long until the next folder is due.
    fn next_wait(&self, now: Instant) -> Option<Duration> {
        self.dirs
            .iter()
            .map(|(_, first, last)| {
                let quiet = (*last + QUIET).saturating_duration_since(now);
                let max = (*first + MAX_DELAY).saturating_duration_since(now);
                quiet.min(max)
            })
            .min()
    }
}

fn run(
    mut watcher: RecommendedWatcher,
    msgs: &Receiver<Msg>,
    out: &Sender<PathBuf>,
    waker: &(dyn Fn() + Send + Sync),
) {
    let mut watched: BTreeSet<PathBuf> = BTreeSet::new();
    let mut pending = Pending::default();
    loop {
        let msg = match pending.next_wait(Instant::now()) {
            Some(wait) => msgs.recv_timeout(wait),
            None => msgs.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match msg {
            Ok(Msg::Set(dirs)) => {
                for gone in watched.difference(&dirs) {
                    let _ = watcher.unwatch(gone);
                }
                for new in dirs.difference(&watched) {
                    // A folder that can't be watched (gone, no access, some
                    // network file systems) still lists; it just won't follow.
                    let _ = watcher.watch(new, RecursiveMode::NonRecursive);
                }
                watched = dirs;
            }
            Ok(Msg::Event(event)) => {
                let now = Instant::now();
                for dir in affected(&event, &watched) {
                    pending.add(dir, now);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        let due = pending.due(Instant::now());
        if !due.is_empty() {
            for dir in due {
                if out.send(dir).is_err() {
                    return;
                }
            }
            waker();
        }
    }
}

/// The watched folders an event touches. An error or an overflow (the OS
/// dropped events) marks every watched folder, so nothing is missed.
fn affected(event: &notify::Result<notify::Event>, watched: &BTreeSet<PathBuf>) -> Vec<PathBuf> {
    let event = match event {
        Ok(e) if e.need_rescan() => return watched.iter().cloned().collect(),
        Ok(e) if e.kind.is_access() => return Vec::new(),
        Ok(e) => e,
        Err(_) => return watched.iter().cloned().collect(),
    };
    let mut dirs = Vec::new();
    for path in &event.paths {
        for dir in [Some(path.as_path()), path.parent()].into_iter().flatten() {
            if watched.contains(dir) && !dirs.iter().any(|d: &PathBuf| d == dir) {
                dirs.push(dir.to_path_buf());
            }
        }
    }
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_waits_for_quiet_but_not_forever() {
        let t0 = Instant::now();
        let mut p = Pending::default();
        p.add("a".into(), t0);
        assert!(p.due(t0 + QUIET / 2).is_empty());
        // Changes keep coming: still waiting...
        p.add("a".into(), t0 + QUIET / 2);
        assert!(p.due(t0 + QUIET).is_empty());
        // ...but never longer than MAX_DELAY.
        for i in 1..10 {
            p.add("a".into(), t0 + QUIET / 2 * i);
        }
        assert_eq!(p.due(t0 + MAX_DELAY), vec![PathBuf::from("a")]);
        assert!(p.next_wait(t0).is_none());
    }

    #[test]
    fn events_map_to_watched_folders() {
        let watched: BTreeSet<PathBuf> = ["/w/a", "/w/b"].iter().map(PathBuf::from).collect();
        let event = notify::Event::new(notify::EventKind::Any)
            .add_path("/w/a/file.txt".into())
            .add_path("/w/b".into())
            .add_path("/elsewhere/x".into());
        let mut dirs = affected(&Ok(event), &watched);
        dirs.sort();
        assert_eq!(dirs, vec![PathBuf::from("/w/a"), PathBuf::from("/w/b")]);
        let overflow =
            notify::Event::new(notify::EventKind::Other).set_flag(notify::event::Flag::Rescan);
        assert_eq!(affected(&Ok(overflow), &watched).len(), 2);
    }

    #[test]
    fn reports_changes_made_by_others() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let mut w = DirWatcher::start(Arc::new(|| {})).unwrap();
        w.set_dirs([dir.clone()].into());
        // Give the thread a moment to install the watch.
        std::thread::sleep(Duration::from_millis(200));
        std::fs::write(dir.join("new.txt"), "x").unwrap();
        let got = w.recv_timeout(Duration::from_secs(10));
        assert_eq!(got.as_deref(), Some(dir.as_path()));
    }
}
