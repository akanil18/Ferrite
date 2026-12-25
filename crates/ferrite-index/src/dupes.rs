//! Duplicate file finder: files under a folder with the same bytes. Files
//! are grouped by size first (free), then by a BLAKE3 hash of their first
//! 64 KB, and only then hashed whole, on the rayon pool. Symlinks are never
//! followed and the crawler's skipped folders are left out. Cancellable.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use rayon::prelude::*;

use crate::content::list_files;

/// Files smaller than this are skipped by default.
pub const MIN_SIZE: u64 = 1024;
/// Bytes hashed in the first pass.
const HEAD: u64 = 64 * 1024;

/// One copy of a duplicated file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Copy {
    pub path: PathBuf,
    pub modified: i64,
}

/// Files with identical contents, oldest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub size: u64,
    pub copies: Vec<Copy>,
}

impl Group {
    /// Space the extra copies take: `(n - 1) × size`.
    pub fn wasted(&self) -> u64 {
        self.size * (self.copies.len() as u64).saturating_sub(1)
    }
}

/// How far a search is, for a progress line (updated as it goes).
#[derive(Debug, Default)]
pub struct Progress {
    /// Files found under the folder (walk done once `candidates` is set).
    pub files: AtomicU64,
    /// Bytes that may need hashing, and bytes hashed so far.
    pub to_hash: AtomicU64,
    pub hashed: AtomicU64,
}

/// Groups of identical files of at least `min_size` bytes under `dir`, the
/// most wasted space first. Empty when cancelled.
pub fn find(
    dir: &Path,
    min_size: u64,
    cancelled: &(dyn Fn() -> bool + Sync),
    progress: &Progress,
) -> Vec<Group> {
    let files = list_files(dir, cancelled);
    progress.files.store(files.len() as u64, Relaxed);
    let mut by_size: HashMap<u64, Vec<Copy>> = HashMap::new();
    for (path, size, modified) in files {
        if size >= min_size.max(1) {
            by_size
                .entry(size)
                .or_default()
                .push(Copy { path, modified });
        }
    }
    let candidates: Vec<(u64, Vec<Copy>)> =
        by_size.into_iter().filter(|(_, c)| c.len() > 1).collect();
    let total: u64 = candidates
        .iter()
        .map(|(size, c)| size * c.len() as u64)
        .sum();
    progress.to_hash.store(total, Relaxed);

    let mut groups: Vec<Group> = candidates
        .into_par_iter()
        .flat_map_iter(|(size, copies)| {
            // Same head, then (when there is more than the head) same bytes.
            let heads = split_by(copies, |p| hash(p, Some(HEAD), cancelled, progress));
            heads
                .into_iter()
                .flat_map(|same_head| {
                    if size <= HEAD {
                        vec![same_head]
                    } else {
                        split_by(same_head, |p| hash(p, None, cancelled, progress))
                    }
                })
                .map(|copies| Group { size, copies })
                .collect::<Vec<_>>()
        })
        .collect();
    if cancelled() {
        return Vec::new();
    }
    for g in &mut groups {
        g.copies.sort_by(|a, b| {
            a.modified
                .cmp(&b.modified)
                .then_with(|| a.path.cmp(&b.path))
        });
    }
    groups.sort_by(|a, b| {
        b.wasted()
            .cmp(&a.wasted())
            .then_with(|| a.copies[0].path.cmp(&b.copies[0].path))
    });
    groups
}

/// Splits `copies` by `key` (files it can't read are dropped), keeping the
/// parts with more than one file.
fn split_by(copies: Vec<Copy>, key: impl Fn(&Path) -> Option<[u8; 32]>) -> Vec<Vec<Copy>> {
    let mut parts: HashMap<[u8; 32], Vec<Copy>> = HashMap::new();
    for c in copies {
        if let Some(k) = key(&c.path) {
            parts.entry(k).or_default().push(c);
        }
    }
    parts.into_values().filter(|p| p.len() > 1).collect()
}

/// BLAKE3 of the first `limit` bytes (all of them for `None`).
fn hash(
    path: &Path,
    limit: Option<u64>,
    cancelled: &(dyn Fn() -> bool + Sync),
    progress: &Progress,
) -> Option<[u8; 32]> {
    if cancelled() {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let mut reader: Box<dyn Read> = match limit {
        Some(n) => Box::new(file.take(n)),
        None => Box::new(file),
    };
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0; 256 * 1024];
    loop {
        let n = reader.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        progress.hashed.fetch_add(n as u64, Relaxed);
        if cancelled() {
            return None;
        }
    }
    Some(*hasher.finalize().as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn groups_identical_files_and_skips_same_size_different_content() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        fs::create_dir_all(d.join("a/deep")).unwrap();
        fs::create_dir_all(d.join("node_modules")).unwrap();
        let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let mut big_other = big.clone();
        *big_other.last_mut().unwrap() ^= 1; // same size and head, other tail
        fs::write(d.join("one.bin"), &big).unwrap();
        fs::write(d.join("a/deep/two.bin"), &big).unwrap();
        fs::write(d.join("a/other.bin"), &big_other).unwrap();
        fs::write(d.join("x.txt"), [7u8; 2000]).unwrap();
        fs::write(d.join("a/y.txt"), [7u8; 2000]).unwrap();
        fs::write(d.join("a/z.txt"), [7u8; 2000]).unwrap();
        fs::write(d.join("a/w.txt"), [8u8; 2000]).unwrap();
        fs::write(d.join("node_modules/x.txt"), [7u8; 2000]).unwrap();
        fs::write(d.join("tiny1"), "hi").unwrap();
        fs::write(d.join("tiny2"), "hi").unwrap();

        let progress = Progress::default();
        let groups = find(d, MIN_SIZE, &|| false, &progress);
        let names: Vec<Vec<String>> = groups
            .iter()
            .map(|g| {
                let mut n: Vec<String> = g
                    .copies
                    .iter()
                    .map(|c| c.path.file_name().unwrap().to_string_lossy().into_owned())
                    .collect();
                n.sort();
                n
            })
            .collect();
        assert_eq!(
            names,
            [vec!["one.bin", "two.bin"], vec!["x.txt", "y.txt", "z.txt"]]
        );
        assert_eq!(groups[0].wasted(), 200_000);
        assert_eq!(groups[1].wasted(), 4000);
        assert_eq!(progress.files.load(Relaxed), 9, "node_modules is skipped");
        assert!(progress.hashed.load(Relaxed) > 0);

        // Tiny files count when asked for; cancelling gives nothing.
        assert_eq!(find(d, 1, &|| false, &progress).len(), 3);
        assert!(find(d, 1, &|| true, &progress).is_empty());
    }
}
