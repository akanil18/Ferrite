//! Walking folder trees in parallel (jwalk) into index records.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use ferrite_core::jobs::CancelToken;
use std::sync::Arc;

use jwalk::{Parallelism, WalkDirGeneric};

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

/// Walks `root` (including it) and calls `batch` with records in groups.
/// Stops early when `cancel` is set. Metadata is read on the walker threads.
pub fn crawl(
    root: &Path,
    options: &CrawlOptions,
    cancel: &CancelToken,
    mut batch: impl FnMut(Vec<Record>),
) {
    let skip = options.skip.clone();
    let walker = WalkDirGeneric::<((), (u64, i64))>::new(root)
        .skip_hidden(false)
        .follow_links(false)
        .parallelism(Parallelism::RayonExistingPool {
            pool: Arc::clone(crate::pool::for_path(root)),
            busy_timeout: None,
        })
        .process_read_dir(move |_depth, _dir, _state, children| {
            for entry in children.iter_mut().flatten() {
                let is_dir = entry.file_type.is_dir();
                if is_dir && skip.iter().any(|s| entry.file_name == s.as_str()) {
                    entry.read_children = None;
                }
                if let Ok(meta) = entry.metadata() {
                    entry.client_state = (if is_dir { 0 } else { meta.len() }, mtime_secs(&meta));
                }
            }
        });
    let mut pending = Vec::with_capacity(4096);
    for entry in walker.into_iter().flatten() {
        if cancel.is_cancelled() {
            return;
        }
        let (size, modified) = entry.client_state;
        pending.push(Record::new(
            &entry.path(),
            size,
            modified,
            entry.file_type.is_dir(),
        ));
        if pending.len() == 4096 {
            batch(std::mem::replace(&mut pending, Vec::with_capacity(4096)));
        }
    }
    if !pending.is_empty() {
        batch(pending);
    }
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
