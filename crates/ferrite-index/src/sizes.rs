//! Folder sizes: how much each child of a folder holds, summed from the
//! index (or by walking folders the index does not cover).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ferrite_core::size_tree::Node;
use rayon::prelude::*;

use crate::index::{Index, NONE};

/// Sizes of the direct children of `dir`, in bytes (folders hold the sum of
/// every file below them).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DirSizes {
    pub dir: PathBuf,
    pub children: HashMap<String, u64>,
    /// Files and folders inside each child folder, where the index knows.
    pub items: HashMap<String, u64>,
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

    /// Files and folders anywhere inside the child folder `name`.
    pub fn items_in(&self, name: &str) -> Option<u64> {
        self.items.get(name).copied()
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

/// Sums file sizes by the child of `dir` they are under.
pub fn aggregate(dir: &Path, index: &Index) -> DirSizes {
    let mut out = DirSizes {
        dir: dir.to_path_buf(),
        ..DirSizes::default()
    };
    let Some(top) = index.branches(dir) else {
        return out;
    };
    // Bytes and items per child, by the child's entry.
    let mut totals: HashMap<u32, (u64, u64)> = HashMap::new();
    let mut last = (NONE, (0, 0));
    for (id, &child) in top.iter().enumerate() {
        if child == NONE {
            continue;
        }
        // Neighbors are mostly in the same child: add up runs.
        if last.0 != child {
            add(&mut totals, last);
            last = (child, (0, 0));
        }
        let id = id as u32;
        if !index.is_dir(id) {
            last.1.0 += index.size(id);
        }
        last.1.1 += u64::from(id != child);
    }
    add(&mut totals, last);
    for (child, (bytes, items)) in totals {
        let name = index.name(child);
        if index.is_dir(child) {
            out.items.insert(name.to_owned(), items);
        }
        out.children.insert(name.to_owned(), bytes);
    }
    out
}

fn add(totals: &mut HashMap<u32, (u64, u64)>, (child, (bytes, items)): (u32, (u64, u64))) {
    if child != NONE {
        let slot = totals.entry(child).or_default();
        slot.0 += bytes;
        slot.1 += items;
    }
}

/// Bytes and files of one file type under a folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TypeTotal {
    /// Lowercase extension without the dot ("" for none), or a category
    /// name when grouped by category.
    pub key: String,
    pub size: u64,
    pub files: usize,
}

/// Totals per extension of every file under `dir` (any depth), biggest
/// first. One parallel pass over the index.
pub fn by_extension(dir: &Path, index: &Index) -> Vec<TypeTotal> {
    let Some(top) = index.branches(dir) else {
        return Vec::new();
    };
    let map = (0..index.len() as u32)
        .into_par_iter()
        .filter(|&id| top[id as usize] != NONE && !index.is_dir(id))
        .fold(
            HashMap::new,
            |mut acc: HashMap<String, (u64, usize)>, id| {
                let slot = acc.entry(extension(index.name(id))).or_default();
                slot.0 += index.size(id);
                slot.1 += 1;
                acc
            },
        )
        .reduce(HashMap::new, |mut a, b| {
            for (k, (size, files)) in b {
                let slot = a.entry(k).or_default();
                slot.0 += size;
                slot.1 += files;
            }
            a
        });
    sorted(map)
}

/// The same totals merged into categories ([`category`]).
pub fn by_category(types: &[TypeTotal]) -> Vec<TypeTotal> {
    let mut map: HashMap<String, (u64, usize)> = HashMap::new();
    for t in types {
        let slot = map.entry(category(&t.key).to_owned()).or_default();
        slot.0 += t.size;
        slot.1 += t.files;
    }
    sorted(map)
}

fn sorted(map: HashMap<String, (u64, usize)>) -> Vec<TypeTotal> {
    let mut out: Vec<TypeTotal> = map
        .into_iter()
        .map(|(key, (size, files))| TypeTotal { key, size, files })
        .collect();
    out.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.key.cmp(&b.key)));
    out
}

/// Lowercase extension of a file name; "" when it has none (a leading dot
/// alone, as in `.bashrc`, is not an extension).
pub fn extension(name: &str) -> String {
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() => name[i + 1..].to_lowercase(),
        _ => String::new(),
    }
}

/// A broad category for an extension (lowercase, no dot).
pub fn category(ext: &str) -> &'static str {
    match ext {
        "mp4" | "mkv" | "mov" | "avi" | "wmv" | "webm" | "m4v" | "flv" | "mpg" | "mpeg" => "Video",
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp" | "heic" | "tif" | "tiff" | "svg"
        | "ico" | "raw" | "cr2" | "nef" | "psd" => "Images",
        "mp3" | "wav" | "flac" | "aac" | "ogg" | "m4a" | "wma" | "opus" => "Audio",
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "odp"
        | "txt" | "md" | "rtf" | "csv" | "epub" => "Documents",
        "zip" | "rar" | "7z" | "tar" | "gz" | "xz" | "bz2" | "zst" | "iso" | "cab" => "Archives",
        "exe" | "dll" | "msi" | "so" | "dylib" | "sys" | "bin" | "app" | "dmg" | "deb" | "rpm" => {
            "Programs"
        }
        "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "c" | "h" | "cpp" | "hpp" | "cs" | "java"
        | "go" | "rb" | "php" | "swift" | "kt" | "lua" | "sh" | "ps1" | "html" | "css" | "json"
        | "toml" | "yaml" | "yml" | "xml" | "sql" => "Code",
        _ => "Other",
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

/// Everything the index has under `dir`, copied out so a size tree can be
/// built elsewhere: parents before their contents.
pub struct Subtree(Vec<SubtreeEntry>);

struct SubtreeEntry {
    id: u32,
    parent: u32,
    name: Box<str>,
    size: u64,
    is_dir: bool,
}

pub fn subtree(dir: &Path, index: &Index) -> Subtree {
    let Some(top) = index.branches(dir) else {
        return Subtree(Vec::new());
    };
    let entries = (0..index.len() as u32)
        .into_par_iter()
        .filter(|&id| top[id as usize] != NONE)
        .map(|id| SubtreeEntry {
            id,
            parent: index.parent[id as usize],
            name: index.name(id).into(),
            size: index.size(id),
            is_dir: index.is_dir(id),
        })
        .collect();
    Subtree(entries)
}

impl Subtree {
    /// The nodes directly in the folder.
    pub fn into_nodes(mut self) -> Vec<Node> {
        // Backwards, so a folder's contents are complete before it is.
        let mut inside: HashMap<u32, Vec<Node>> = HashMap::new();
        let mut last = NONE;
        while let Some(e) = self.0.pop() {
            let node = if e.is_dir {
                Node::folder(&e.name, inside.remove(&e.id).unwrap_or_default())
            } else {
                Node::file(&e.name, e.size)
            };
            inside.entry(e.parent).or_default().push(node);
            last = e.parent;
        }
        // The first entry is directly in the folder.
        inside.remove(&last).unwrap_or_default()
    }
}

/// One folder found by [`walk_tree`]. Ids grow downwards: a folder's is
/// always bigger than its parent's.
struct WalkedFolder {
    id: usize,
    parent: usize,
    name: String,
    children: Vec<Node>,
}

/// Every file under `dir` with its size, as a tree. Reads the disk the way
/// [`walk_total`] does; `None` when `cancelled` turns true.
pub fn walk_tree(dir: &Path, name: &str, cancelled: &(dyn Fn() -> bool + Sync)) -> Option<Node> {
    let (tx, rx) = crossbeam_channel::unbounded();
    let walk = TreeWalk {
        next_id: &AtomicU64::new(1),
        stop: &AtomicBool::new(false),
        cancelled,
        found: &tx,
    };
    crate::pool::for_path(dir)
        .scope(|scope| walk.folder(scope, dir.to_path_buf(), name.to_owned(), 0, 0));
    if walk.stop.load(Ordering::Relaxed) {
        return None;
    }
    let mut folders: Vec<WalkedFolder> = rx.try_iter().collect();
    // Bottom-up: each folder is complete before it joins its parent.
    folders.sort_unstable_by_key(|f| f.id);
    while let Some(folder) = folders.pop() {
        let node = Node::folder(&folder.name, folder.children);
        if folder.id == 0 {
            return Some(node);
        }
        // Ids have no gaps, so they are positions too.
        folders[folder.parent].children.push(node);
    }
    None
}

#[derive(Clone, Copy)]
struct TreeWalk<'a> {
    next_id: &'a AtomicU64,
    stop: &'a AtomicBool,
    cancelled: &'a (dyn Fn() -> bool + Sync),
    found: &'a crossbeam_channel::Sender<WalkedFolder>,
}

impl<'a> TreeWalk<'a> {
    fn folder(
        self,
        scope: &rayon::Scope<'a>,
        dir: PathBuf,
        name: String,
        id: usize,
        parent: usize,
    ) {
        if self.stop.load(Ordering::Relaxed) || (self.cancelled)() {
            self.stop.store(true, Ordering::Relaxed);
            return;
        }
        // An unreadable folder still reports itself, empty.
        let (files, dirs) = list_children(&dir);
        let children = files.iter().map(|(n, size)| Node::file(n, *size)).collect();
        let _ = self.found.send(WalkedFolder {
            id,
            parent,
            name,
            children,
        });
        for name in dirs {
            let child = self.next_id.fetch_add(1, Ordering::Relaxed) as usize;
            let path = dir.join(&name);
            scope.spawn(move |scope| self.folder(scope, path, name, child, id));
        }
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
    use crate::index::Record;
    use std::path::MAIN_SEPARATOR;

    fn index(records: impl IntoIterator<Item = Record>) -> Index {
        let mut index = Index::default();
        index.extend(records);
        index
    }

    fn rec(path: &str, size: u64, is_dir: bool) -> Record {
        Record::new(Path::new(path), size, 0, is_dir)
    }

    #[test]
    fn sums_files_by_child() {
        let sep = MAIN_SEPARATOR;
        let p = |s: &str| s.replace('/', &sep.to_string());
        let records = vec![
            rec(&p("/r"), 0, true),
            rec(&p("/r/a"), 0, true),
            rec(&p("/r/a/x.bin"), 100, false),
            rec(&p("/r/a/deep/y.bin"), 50, false),
            rec(&p("/r/b.txt"), 7, false),
            rec(&p("/r/empty"), 0, true),
            rec(&p("/rr/other.txt"), 999, false),
            rec(&p("/elsewhere/z"), 1, false),
        ];
        let sizes = aggregate(Path::new(&p("/r")), &index(records));
        assert_eq!(sizes.get("a"), Some(150));
        assert_eq!(sizes.get("b.txt"), Some(7));
        assert_eq!(sizes.get("empty"), Some(0));
        assert_eq!(sizes.get("other.txt"), None, "/rr is not under /r");
        assert_eq!(sizes.total(), 157);
        assert_eq!(sizes.items_in("a"), Some(3));
        assert_eq!(sizes.items_in("empty"), Some(0));
        assert_eq!(sizes.items_in("b.txt"), None, "files hold no items");
        assert_eq!(
            sizes.sorted(),
            vec![("a".to_owned(), 150), ("b.txt".to_owned(), 7)]
        );
    }

    #[test]
    fn size_walks_do_not_follow_link_loops() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("a/b")).unwrap();
        std::fs::write(tmp.path().join("a/b/file"), [0u8; 10]).unwrap();
        assert!(crate::crawl::tests::make_loop(
            &tmp.path().join("a/b/up"),
            &tmp.path().join("a")
        ));
        assert_eq!(walk_total(tmp.path(), &|| false), Some(10));
    }

    #[test]
    fn walked_and_indexed_trees_agree() {
        let tmp = tempfile::tempdir().unwrap();
        for d in ["a/b/c", "a/d", "e"] {
            std::fs::create_dir_all(tmp.path().join(d)).unwrap();
        }
        let files = [("a/b/c/deep.bin", 900), ("a/d/x", 30), ("top.txt", 5)];
        let mut records = vec![
            rec("/elsewhere/z", 1, false),
            Record::new(tmp.path(), 0, 0, true),
        ];
        for (name, size) in files {
            let path = tmp.path().join(Path::new(name).iter().collect::<PathBuf>());
            std::fs::write(&path, vec![0u8; size]).unwrap();
            records.push(Record::new(&path, size as u64, 0, false));
        }
        let mut walked = walk_tree(tmp.path(), "r", &|| false).unwrap();
        assert_eq!((walked.size, walked.children.len()), (935, 3));
        assert_eq!(&*walked.children[0].children[0].name, "b");
        walked.prune(); // drops the empty folder, which the index list lacks
        let listed = subtree(tmp.path(), &index(records)).into_nodes();
        assert_eq!(Node::folder("r", listed).children, walked.children);
        assert_eq!(walk_tree(tmp.path(), "r", &|| true), None);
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

    #[test]
    fn totals_by_extension_and_category() {
        let rec = |p: &str, size, is_dir| Record::new(Path::new(p), size, 0, is_dir);
        let records = [
            rec("/r", 0, true),
            rec("/r/a/Movie.MP4", 1000, false),
            rec("/r/a/b/clip.mp4", 500, false),
            rec("/r/notes.txt", 10, false),
            rec("/r/.bashrc", 7, false),
            rec("/r/Makefile", 3, false),
            rec("/r/photo.jpg", 200, false),
            rec("/other/x.mp4", 9999, false),
        ];
        let types = by_extension(Path::new("/r"), &index(records));
        let keys: Vec<(&str, u64, usize)> = types
            .iter()
            .map(|t| (t.key.as_str(), t.size, t.files))
            .collect();
        assert_eq!(
            keys,
            [
                ("mp4", 1500, 2),
                ("jpg", 200, 1),
                ("", 10, 2),
                ("txt", 10, 1)
            ]
        );
        let cats = by_category(&types);
        let keys: Vec<(&str, u64)> = cats.iter().map(|t| (t.key.as_str(), t.size)).collect();
        assert_eq!(
            keys,
            [
                ("Video", 1500),
                ("Images", 200),
                ("Documents", 10),
                ("Other", 10)
            ]
        );
        assert_eq!(extension("archive.tar.gz"), "gz");
        assert_eq!(extension("trailing."), "");
    }
}
