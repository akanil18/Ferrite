//! Folder sizes: how much each child of a folder holds, summed from the
//! index (or by walking folders the index does not cover).

use std::collections::HashMap;
use std::path::{MAIN_SEPARATOR, Path, PathBuf};

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rayon::prelude::*;

use crate::index::Record;

/// Sizes of the direct children of `dir`, in bytes (folders hold the sum of
/// every file below them).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DirSizes {
    pub dir: PathBuf,
    pub children: HashMap<String, u64>,
    /// Child folders still being measured. A size they already have is
    /// provisional (from an earlier measurement).
    pub measuring: BTreeSet<String>,
    /// Every child has its final size.
    pub complete: bool,
}

impl DirSizes {
    pub fn total(&self) -> u64 {
        self.children.values().sum()
    }

    pub fn get(&self, name: &str) -> Option<u64> {
        self.children.get(name).copied()
    }

    /// Children, biggest first (ties by name), without empty ones.
    pub fn sorted(&self) -> Vec<(String, u64)> {
        let mut out: Vec<(String, u64)> = self
            .children
            .iter()
            .filter(|(_, size)| **size > 0)
            .map(|(name, size)| (name.clone(), *size))
            .collect();
        out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        out
    }
}

/// Sums file sizes in `records` by the child of `dir` they are under.
pub fn aggregate(dir: &Path, records: &[Record]) -> DirSizes {
    let mut prefix = dir.to_string_lossy().into_owned();
    if !prefix.ends_with(['/', '\\']) {
        prefix.push(MAIN_SEPARATOR);
    }
    let children = records
        .par_chunks(16 * 1024)
        .fold(HashMap::new, |mut acc: HashMap<String, u64>, chunk| {
            for r in chunk {
                let Some(rest) = r.path.strip_prefix(prefix.as_str()) else {
                    continue;
                };
                let child = rest.split(['/', '\\']).next().unwrap_or(rest);
                if child.is_empty() {
                    continue;
                }
                let slot = acc.entry(child.to_owned()).or_default();
                if !r.is_dir {
                    *slot += r.size;
                }
            }
            acc
        })
        .reduce(HashMap::new, |mut a, b| {
            for (k, v) in b {
                *a.entry(k).or_default() += v;
            }
            a
        });
    DirSizes {
        dir: dir.to_path_buf(),
        children,
        ..DirSizes::default()
    }
}

/// Total size of the files under `dir`, walking the disk. Folders are
/// read in parallel on the shared low-priority pool (one thread on hard
/// disks), and file sizes come with the
/// listing (on Windows `FindNextFile` returns them, so there is no extra
/// call per file). Links and junctions are neither counted nor followed;
/// unreadable folders count as empty. Returns `None` when `cancelled`
/// turns true.
pub fn walk_total(dir: &Path, cancelled: &(dyn Fn() -> bool + Sync)) -> Option<u64> {
    let total = AtomicU64::new(0);
    let stop = AtomicBool::new(false);
    let walk = Walk {
        total: &total,
        stop: &stop,
        cancelled,
    };
    crate::pool::for_path(dir).scope(|scope| walk.folder(scope, dir.to_path_buf()));
    (!stop.load(Ordering::Relaxed)).then(|| total.load(Ordering::Relaxed))
}

/// The `limit` biggest files under `dir` passing `query`, found by
/// walking the disk (for folders the index does not cover). `None` when
/// cancelled.
pub fn walk_largest(
    dir: &Path,
    query: &crate::filter::Query,
    now: i64,
    limit: usize,
    cancelled: &dyn Fn() -> bool,
) -> Option<Vec<crate::index::Record>> {
    use crate::index::{Record, TopN};
    let text = query.text.to_lowercase();
    let mut top = TopN::new(limit);
    let mut stack = vec![dir.to_path_buf()];
    while let Some(folder) = stack.pop() {
        if cancelled() {
            return None;
        }
        let Ok(read) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in read.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                stack.push(entry.path());
                continue;
            }
            if !kind.is_file() {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            let modified = crate::crawl::mtime_secs(&meta);
            let pass = (text.is_empty() || name.to_lowercase().contains(&text))
                && (!query.has_filters() || query.accepts(&name, false, meta.len(), modified, now))
                && (query.tags.is_empty()
                    || query
                        .only
                        .as_ref()
                        .is_some_and(|o| o.contains(&*entry.path().to_string_lossy())));
            if pass {
                top.push(meta.len(), (entry.path(), modified));
            }
        }
    }
    Some(
        top.into_sorted()
            .into_iter()
            .map(|(size, (path, modified))| Record::new(&path, size, modified, false))
            .collect(),
    )
}

#[derive(Clone, Copy)]
struct Walk<'a> {
    total: &'a AtomicU64,
    stop: &'a AtomicBool,
    cancelled: &'a (dyn Fn() -> bool + Sync),
}

impl<'a> Walk<'a> {
    fn folder(self, scope: &rayon::Scope<'a>, dir: PathBuf) {
        if self.stop.load(Ordering::Relaxed) {
            return;
        }
        if (self.cancelled)() {
            self.stop.store(true, Ordering::Relaxed);
            return;
        }
        let Ok(read) = std::fs::read_dir(&dir) else {
            return;
        };
        let mut sum = 0;
        for entry in read.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                let path = entry.path();
                scope.spawn(move |scope| self.folder(scope, path));
            } else if kind.is_file() {
                sum += entry.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
        self.total.fetch_add(sum, Ordering::Relaxed);
    }
}

/// A folder's direct children split for measuring: files with their sizes,
/// and the names of the child folders.
pub fn list_children(dir: &Path) -> (Vec<(String, u64)>, Vec<String>) {
    let (mut files, mut dirs) = (Vec::new(), Vec::new());
    let Ok(read) = std::fs::read_dir(dir) else {
        return (files, dirs);
    };
    for entry in read.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => dirs.push(name),
            Ok(kind) if kind.is_file() => {
                files.push((name, entry.metadata().map(|m| m.len()).unwrap_or(0)));
            }
            _ => {}
        }
    }
    (files, dirs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(path: &str, size: u64, is_dir: bool) -> Record {
        Record::new(Path::new(path), size, 0, is_dir)
    }

    #[test]
    fn sums_files_by_child() {
        let sep = MAIN_SEPARATOR;
        let p = |s: &str| s.replace('/', &sep.to_string());
        let records = vec![
            rec(&p("/r/a"), 0, true),
            rec(&p("/r/a/x.bin"), 100, false),
            rec(&p("/r/a/deep/y.bin"), 50, false),
            rec(&p("/r/b.txt"), 7, false),
            rec(&p("/r/empty"), 0, true),
            rec(&p("/rr/other.txt"), 999, false),
            rec(&p("/elsewhere/z"), 1, false),
        ];
        let sizes = aggregate(Path::new(&p("/r")), &records);
        assert_eq!(sizes.get("a"), Some(150));
        assert_eq!(sizes.get("b.txt"), Some(7));
        assert_eq!(sizes.get("empty"), Some(0));
        assert_eq!(sizes.get("other.txt"), None, "/rr is not under /r");
        assert_eq!(sizes.total(), 157);
        assert_eq!(
            sizes.sorted(),
            vec![("a".to_owned(), 150), ("b.txt".to_owned(), 7)]
        );
    }

    #[test]
    fn walks_folders_and_lists_children() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("n/deep/deeper")).unwrap();
        std::fs::write(tmp.path().join("n/deep/a"), [0u8; 300]).unwrap();
        std::fs::write(tmp.path().join("n/deep/deeper/c"), [0u8; 1000]).unwrap();
        std::fs::write(tmp.path().join("n/b"), [0u8; 20]).unwrap();
        std::fs::write(tmp.path().join("top.txt"), [0u8; 5]).unwrap();
        assert_eq!(walk_total(&tmp.path().join("n"), &|| false), Some(1320));
        assert_eq!(walk_total(&tmp.path().join("n"), &|| true), None);
        assert_eq!(walk_total(&tmp.path().join("missing"), &|| false), Some(0));
        let (files, dirs) = list_children(tmp.path());
        assert_eq!(files, [("top.txt".to_owned(), 5)]);
        assert_eq!(dirs, ["n"]);
    }

    #[test]
    #[ignore = "timing; run with --release -- --ignored --nocapture"]
    fn walks_200k_files_quickly() {
        let tmp = tempfile::tempdir().unwrap();
        for d in 0..200 {
            let dir = tmp.path().join(format!("d{d}/sub"));
            std::fs::create_dir_all(&dir).unwrap();
            for f in 0..1000 {
                std::fs::write(dir.join(format!("f{f}")), [0u8; 3]).unwrap();
            }
        }
        let start = std::time::Instant::now();
        let total = walk_total(tmp.path(), &|| false);
        println!("200k files in {:?}", start.elapsed());
        assert_eq!(total, Some(600_000));
    }
}
