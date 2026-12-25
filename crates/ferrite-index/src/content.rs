//! Content search (`content:` in search): finds text inside the files under
//! a folder, reading them from disk on a worker. Binary files, very large
//! files and the crawler's skipped folders (`.git`, `node_modules`, ...)
//! are left out. Cancellable between files.

use std::path::{Path, PathBuf};

use rayon::prelude::*;

use crate::crawl::{DEFAULT_SKIP, mtime_secs};
use crate::filter::Query;

/// Files bigger than this are not read.
pub const MAX_FILE: u64 = 32 << 20;
/// Bytes checked for a NUL to call a file binary.
const SNIFF: usize = 8000;
/// Longest matching line kept for display.
const MAX_LINE: usize = 240;

/// A file holding the text, with its first matching line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentHit {
    pub path: PathBuf,
    pub size: u64,
    pub modified: i64,
    /// 1-based line number.
    pub line: usize,
    /// The line, trimmed and shortened.
    pub text: String,
}

/// How a search went.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Scanned {
    pub files: usize,
    pub hits: usize,
    /// Stopped at the limit (more files may match).
    pub truncated: bool,
}

/// Case-insensitive unless `needle` has an uppercase letter (smart case).
struct Needle {
    text: String,
    ignore_case: bool,
}

impl Needle {
    fn new(text: &str) -> Self {
        let ignore_case = !text.chars().any(char::is_uppercase);
        Self {
            text: if ignore_case {
                text.to_lowercase()
            } else {
                text.to_owned()
            },
            ignore_case,
        }
    }

    /// The first line holding the needle: (1-based number, line).
    fn find(&self, bytes: &[u8]) -> Option<(usize, String)> {
        let text = String::from_utf8_lossy(bytes);
        text.lines().enumerate().find_map(|(i, line)| {
            let hit = if self.ignore_case {
                line.to_lowercase().contains(&self.text)
            } else {
                line.contains(&self.text)
            };
            hit.then(|| (i + 1, shorten(line.trim())))
        })
    }
}

fn shorten(line: &str) -> String {
    if line.len() <= MAX_LINE {
        return line.to_owned();
    }
    let mut end = MAX_LINE;
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &line[..end])
}

/// Searches the files under `dir` whose names pass `query` (its text, as a
/// substring of the name, and its filters) for `query.content`. Each hit
/// goes to `on_hit` as found; stops after `limit` hits or when `cancelled`.
pub fn search(
    dir: &Path,
    query: &Query,
    now: i64,
    limit: usize,
    cancelled: &(dyn Fn() -> bool + Sync),
    on_hit: &(dyn Fn(ContentHit) + Sync),
) -> Scanned {
    let Some(content) = query.content.as_deref() else {
        return Scanned::default();
    };
    let needle = Needle::new(content);
    let name_text = query.text.to_lowercase();
    let files = list_files(dir, cancelled);
    let hits = std::sync::atomic::AtomicUsize::new(0);
    let scanned = std::sync::atomic::AtomicUsize::new(0);
    use std::sync::atomic::Ordering::Relaxed;
    files.par_iter().for_each(|(path, size, modified)| {
        if cancelled() || hits.load(Relaxed) >= limit {
            return;
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if !name_text.is_empty() && !name.contains(&name_text) {
            return;
        }
        if query.has_filters() && !query.accepts(&name, false, *size, *modified, now) {
            return;
        }
        if *size > MAX_FILE {
            return;
        }
        let Ok(bytes) = std::fs::read(path) else {
            return;
        };
        scanned.fetch_add(1, Relaxed);
        if bytes[..bytes.len().min(SNIFF)].contains(&0) {
            return; // binary
        }
        if let Some((line, text)) = needle.find(&bytes)
            && hits.fetch_add(1, Relaxed) < limit
        {
            on_hit(ContentHit {
                path: path.clone(),
                size: *size,
                modified: *modified,
                line,
                text,
            });
        }
    });
    let found = hits.load(Relaxed);
    Scanned {
        files: scanned.load(Relaxed),
        hits: found.min(limit),
        truncated: found >= limit,
    }
}

/// Every file under `dir` with its size and mtime, skipping the crawler's
/// skipped folders. Empty when cancelled.
pub(crate) fn list_files(dir: &Path, cancelled: &dyn Fn() -> bool) -> Vec<(PathBuf, u64, i64)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(folder) = stack.pop() {
        if cancelled() {
            return Vec::new();
        }
        let Ok(read) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in read.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                let name = entry.file_name();
                if !DEFAULT_SKIP.iter().any(|s| name == *s) {
                    stack.push(entry.path());
                }
            } else if kind.is_file()
                && let Ok(meta) = entry.metadata()
            {
                out.push((entry.path(), meta.len(), mtime_secs(&meta)));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn run(dir: &Path, q: &str, limit: usize) -> (Vec<(String, usize, String)>, Scanned) {
        let hits = Mutex::new(Vec::new());
        let scanned = search(dir, &Query::parse(q), 0, limit, &|| false, &|h| {
            let name = h.path.file_name().unwrap().to_string_lossy().into_owned();
            hits.lock().unwrap().push((name, h.line, h.text));
        });
        let mut hits = hits.into_inner().unwrap();
        hits.sort();
        (hits, scanned)
    }

    #[test]
    fn finds_text_in_files_and_skips_binaries_and_skipped_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::create_dir_all(d.join("node_modules/x")).unwrap();
        std::fs::write(d.join("src/main.rs"), "fn main() {\n    // TODO: tidy\n}\n").unwrap();
        std::fs::write(d.join("notes.md"), "todo list\nmore").unwrap();
        std::fs::write(d.join("blob.bin"), b"todo\0\x01").unwrap();
        std::fs::write(d.join("node_modules/x/i.js"), "todo").unwrap();

        let (hits, scanned) = run(d, "content:todo", 10);
        assert_eq!(
            hits,
            [
                ("main.rs".into(), 2, "// TODO: tidy".into()),
                ("notes.md".into(), 1, "todo list".into()),
            ]
        );
        assert_eq!(scanned.files, 3, "node_modules is skipped");
        assert!(!scanned.truncated);

        // Uppercase means exact case; name filters still apply.
        let (hits, _) = run(d, "content:TODO", 10);
        assert_eq!(hits.len(), 1);
        let (hits, _) = run(d, "ext:md content:todo", 10);
        assert_eq!(hits[0].0, "notes.md");
        let (hits, _) = run(d, "main content:\"fn main\"", 10);
        assert_eq!(hits[0].0, "main.rs");

        let (hits, scanned) = run(d, "content:todo", 1);
        assert_eq!(hits.len(), 1);
        assert!(scanned.truncated);
    }

    #[test]
    fn cancelled_searches_stop() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a.txt"), "x").unwrap();
        let s = search(
            tmp.path(),
            &Query::parse("content:x"),
            0,
            10,
            &|| true,
            &|_| panic!("no hits after cancel"),
        );
        assert_eq!(s.hits, 0);
    }

    #[test]
    fn long_lines_are_shortened_on_a_char_boundary() {
        let line = "é".repeat(200);
        let short = shorten(&line);
        assert!(short.ends_with('…') && short.len() <= MAX_LINE + 3);
    }
}
