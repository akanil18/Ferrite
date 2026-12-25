//! Walking folder trees in parallel into index records.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use crossbeam_channel::Sender;
use ferrite_core::jobs::CancelToken;

use crate::index::Record;

/// What to index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrawlOptions {
    pub roots: Vec<PathBuf>,
    /// Folder names never entered (still indexed themselves).
    pub skip: Vec<String>,
    /// Where the index is saved between runs, if it is.
    pub cache: Option<PathBuf>,
}

/// Folders that are huge, churn constantly or are never searched for.
pub const DEFAULT_SKIP: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "__pycache__",
    ".cache",
    "$RECYCLE.BIN",
    "System Volume Information",
    "AppData",
    "Library",
];

impl CrawlOptions {
    pub fn new(roots: Vec<PathBuf>) -> Self {
        Self {
            roots,
            skip: DEFAULT_SKIP.iter().map(|s| (*s).to_owned()).collect(),
            cache: None,
        }
    }

    /// Leaves out folders with these names instead of [`DEFAULT_SKIP`].
    pub fn skipping(mut self, names: Vec<String>) -> Self {
        self.skip = names;
        self
    }

    /// Saves the index in `file` and starts from it next time.
    pub fn cached_in(mut self, file: Option<PathBuf>) -> Self {
        self.cache = file;
        self
    }

    /// Whether `path` is inside a skipped folder (below a root).
    pub fn is_skipped(&self, path: &Path) -> bool {
        let Some(root) = self.roots.iter().find(|r| path.starts_with(r)) else {
            return true;
        };
        let Ok(rest) = path.strip_prefix(root) else {
            return true;
        };
        let mut parts: Vec<_> = rest.components().collect();
        parts.pop(); // the entry itself may be a skipped folder; it is indexed
        parts
            .iter()
            .any(|c| self.skip.iter().any(|s| c.as_os_str() == s.as_str()))
    }
}

/// Unix seconds of a metadata's mtime, 0 if unknown.
pub fn mtime_secs(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as i64)
}

/// A record for one path, from a fresh `symlink_metadata`.
pub fn record_for(path: &Path) -> Option<Record> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    let is_dir = meta.is_dir();
    Some(Record::new(
        path,
        if is_dir { 0 } else { meta.len() },
        mtime_secs(&meta),
        is_dir,
    ))
}

/// Records for what is directly in `folder`; `None` if it can't be read.
pub fn list(folder: &Path) -> Option<Vec<Record>> {
    let entries = std::fs::read_dir(folder).ok()?.flatten();
    Some(
        entries
            .filter_map(|e| {
                // Comes with the listing on Windows, so no call per file.
                let meta = e.metadata().ok()?;
                let is_dir = meta.is_dir();
                let size = if is_dir { 0 } else { meta.len() };
                Some(Record::new(&e.path(), size, mtime_secs(&meta), is_dir))
            })
            .collect(),
    )
}

/// Walks `root` (including it) in parallel and calls `batch` with records in
/// groups. Folders come before their contents, but otherwise in the order
/// they were read, so one slow folder doesn't hold back the rest. Stops
/// early when `cancel` is set.
pub fn crawl(
    root: &Path,
    options: &CrawlOptions,
    cancel: &CancelToken,
    batch: impl FnMut(Vec<Record>),
) {
    crawl_counting(root, options, cancel, &AtomicU64::new(0), batch);
}

/// Like [`crawl`], counting the folders that can't be read in `denied`.
pub fn crawl_counting(
    root: &Path,
    options: &CrawlOptions,
    cancel: &CancelToken,
    denied: &AtomicU64,
    mut batch: impl FnMut(Vec<Record>),
) {
    let Some(first) = record_for(root) else {
        return;
    };
    let is_dir = first.is_dir;
    let mut pending = vec![first];
    if is_dir {
        let (tx, rx) = crossbeam_channel::unbounded();
        let walk = Walk {
            skip: &options.skip,
            cancel,
            denied,
        };
        crate::pool::for_path(root).in_place_scope(|scope| {
            let root = root.to_path_buf();
            scope.spawn(move |scope| walk.folder(scope, &root, tx));
            // Ends when the last folder's sender is gone.
            for records in rx {
                pending.extend(records);
                if pending.len() >= BATCH {
                    batch(std::mem::take(&mut pending));
                }
            }
        });
    }
    if !pending.is_empty() && !cancel.is_cancelled() {
        batch(pending);
    }
}

/// Records per batch, at least (except the last).
const BATCH: usize = 4096;

#[derive(Clone, Copy)]
struct Walk<'a> {
    skip: &'a [String],
    cancel: &'a CancelToken,
    denied: &'a AtomicU64,
}

impl<'a> Walk<'a> {
    fn folder(self, scope: &rayon::Scope<'a>, dir: &Path, tx: Sender<Vec<Record>>) {
        if self.cancel.is_cancelled() {
            return;
        }
        let Some(records) = list(dir) else {
            self.denied.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let inside: Vec<PathBuf> = enterable(&records, self.skip).collect();
        // Before its folders are walked, so parents always come first.
        if tx.send(records).is_err() {
            return;
        }
        for dir in inside {
            let tx = tx.clone();
            scope.spawn(move |scope| self.folder(scope, &dir, tx));
        }
    }
}

/// The folders among `records` whose contents are indexed too.
fn enterable<'r>(records: &'r [Record], skip: &'r [String]) -> impl Iterator<Item = PathBuf> + 'r {
    records
        .iter()
        .filter(|r| r.is_dir && !skip.iter().any(|s| r.name() == s))
        .map(Record::path_buf)
}

/// Everything in and at `root`, read on the calling thread. For small
/// folders: it doesn't have to wait for other walks to leave the pool.
pub fn crawl_here(root: &Path, options: &CrawlOptions, cancel: &CancelToken) -> Vec<Record> {
    let mut out: Vec<Record> = record_for(root).into_iter().collect();
    let mut stack: Vec<PathBuf> = enterable(&out, &options.skip).collect();
    while let Some(dir) = stack.pop() {
        if cancel.is_cancelled() {
            break;
        }
        let records = list(&dir).unwrap_or_default();
        stack.extend(enterable(&records, &options.skip));
        out.extend(records);
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn crawls_with_sizes_and_skips() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("src/deep")).unwrap();
        fs::create_dir_all(tmp.path().join("node_modules/pkg")).unwrap();
        fs::write(tmp.path().join("src/deep/a.rs"), "12345").unwrap();
        fs::write(tmp.path().join("node_modules/pkg/x.js"), "x").unwrap();
        let options = CrawlOptions::new(vec![tmp.path().to_path_buf()]);
        let mut records = Vec::new();
        crawl(tmp.path(), &options, &CancelToken::new(), |b| {
            records.extend(b)
        });
        let mut names: Vec<&str> = records.iter().map(|r| r.name()).collect();
        names.sort();
        assert!(names.contains(&"a.rs"));
        assert!(names.contains(&"node_modules"));
        assert!(!names.contains(&"pkg"));
        let a = records.iter().find(|r| r.name() == "a.rs").unwrap();
        assert_eq!(a.size, 5);
        assert!(a.modified > 0);
        assert!(options.is_skipped(&tmp.path().join("node_modules/pkg/x.js")));
        assert!(!options.is_skipped(&tmp.path().join("node_modules")));
        assert!(!options.is_skipped(&tmp.path().join("src/deep/a.rs")));
    }

    /// A junction (Windows) or symlink pointing back up the tree.
    pub(crate) fn make_loop(link: &std::path::Path, target: &std::path::Path) -> bool {
        #[cfg(windows)]
        {
            let fix = |p: &std::path::Path| p.to_string_lossy().replace('/', "\\");
            std::process::Command::new("cmd")
                .arg("/C")
                .arg("mklink")
                .arg("/J")
                .arg(fix(link))
                .arg(fix(target))
                .output()
                .is_ok_and(|o| o.status.success())
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
    }

    #[test]
    fn both_walks_agree_and_parents_come_first() {
        let tmp = tempfile::tempdir().unwrap();
        for d in 0..30 {
            let dir = tmp.path().join(format!("d{}/e{d}/f", d % 4));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("x"), "x").unwrap();
        }
        let options = CrawlOptions::new(vec![tmp.path().to_path_buf()]);
        let mut records = Vec::new();
        crawl(tmp.path(), &options, &CancelToken::new(), |b| {
            records.extend(b)
        });
        let mut seen = std::collections::HashSet::new();
        for r in &records {
            assert!(seen.is_empty() || seen.contains(r.parent()), "{}", r.path);
            seen.insert(r.path.to_string());
        }
        let mut here = crawl_here(tmp.path(), &options, &CancelToken::new());
        here.sort_by(|a, b| a.path.cmp(&b.path));
        records.sort_by(|a, b| a.path.cmp(&b.path));
        // Folder times in a listing can be updated late (NTFS), so a second
        // walk may see a newer one: compare what was found, not when.
        let found = |r: &[Record]| -> Vec<_> {
            r.iter()
                .map(|r| (r.path.to_string(), r.size, r.is_dir))
                .collect()
        };
        assert_eq!(found(&records), found(&here));
        assert_eq!(records.len(), 1 + 4 + 30 + 30 + 30);
    }

    #[test]
    fn unreadable_folders_are_counted() {
        let denied = AtomicU64::new(0);
        let options = CrawlOptions::new(Vec::new());
        let (tx, rx) = crossbeam_channel::unbounded();
        let cancel = CancelToken::new();
        let walk = Walk {
            skip: &options.skip,
            cancel: &cancel,
            denied: &denied,
        };
        let gone = tempfile::tempdir().unwrap().path().join("gone");
        crate::pool::background().in_place_scope(|scope| walk.folder(scope, &gone, tx));
        assert_eq!(denied.load(Ordering::Relaxed), 1);
        assert!(rx.recv().is_err());
    }

    #[test]
    fn link_loops_are_not_followed() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("a/b")).unwrap();
        fs::write(tmp.path().join("a/b/file.txt"), "123").unwrap();
        assert!(make_loop(&tmp.path().join("a/b/up"), &tmp.path().join("a")));
        let options = CrawlOptions::new(vec![tmp.path().to_path_buf()]);
        let mut records = Vec::new();
        crawl(tmp.path(), &options, &CancelToken::new(), |b| {
            records.extend(b)
        });
        let files = records.iter().filter(|r| r.name() == "file.txt").count();
        assert_eq!(files, 1, "the loop was followed");
        assert!(records.iter().any(|r| r.name() == "up"));
    }
}
