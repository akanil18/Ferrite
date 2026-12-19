//! Folder sizes: how much each child of a folder holds, summed from the
//! index (or by walking folders the index does not cover).

use std::collections::HashMap;
use std::path::{MAIN_SEPARATOR, Path, PathBuf};

use jwalk::{Parallelism, WalkDir};
use rayon::prelude::*;

use crate::index::Record;

/// Sizes of the direct children of `dir`, in bytes (folders hold the sum of
/// every file below them).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DirSizes {
    pub dir: PathBuf,
    pub children: HashMap<String, u64>,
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
    }
}

/// Total size of the files under `dir`, walking the disk. Returns `None`
/// when `cancelled` turns true.
pub fn walk_total(dir: &Path, cancelled: &dyn Fn() -> bool) -> Option<u64> {
    let mut total = 0;
    for entry in WalkDir::new(dir)
        .skip_hidden(false)
        .follow_links(false)
        .parallelism(Parallelism::RayonNewPool(0))
        .into_iter()
        .flatten()
    {
        if cancelled() {
            return None;
        }
        if entry.file_type().is_file() {
            total += entry.metadata().map(|m| m.len()).unwrap_or(0);
        }
    }
    Some(total)
}

/// Sizes of every child of `dir` from the disk (for folders the index does
/// not cover). `walk` decides which child folders get walked; the others
/// keep the size they already have.
pub fn fill_from_disk(
    mut sizes: DirSizes,
    walk: impl Fn(&Path) -> bool,
    cancelled: &dyn Fn() -> bool,
) -> Option<DirSizes> {
    let Ok(read) = std::fs::read_dir(&sizes.dir) else {
        return Some(sizes);
    };
    for entry in read.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() && walk(&path) {
            let size = walk_total(&path, cancelled)?;
            sizes.children.insert(name, size);
        } else if kind.is_file() && !sizes.children.contains_key(&name) {
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            sizes.children.insert(name, size);
        }
    }
    Some(sizes)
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
    fn walks_the_disk_for_uncovered_folders() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("n/deep")).unwrap();
        std::fs::write(tmp.path().join("n/deep/a"), [0u8; 300]).unwrap();
        std::fs::write(tmp.path().join("n/b"), [0u8; 20]).unwrap();
        std::fs::write(tmp.path().join("top.txt"), [0u8; 5]).unwrap();
        let start = DirSizes {
            dir: tmp.path().to_path_buf(),
            children: HashMap::new(),
        };
        let sizes = fill_from_disk(start, |_| true, &|| false).unwrap();
        assert_eq!(sizes.get("n"), Some(320));
        assert_eq!(sizes.get("top.txt"), Some(5));
        assert_eq!(walk_total(&tmp.path().join("n"), &|| true), None);
    }
}
