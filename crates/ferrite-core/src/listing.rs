//! Streaming directory listing. Runs on a worker thread, never the UI thread.
//!
//! Folders that list quickly produce a single sorted [`ListingMsg::Done`].
//! Big folders first stream [`ListingMsg::Chunk`]s in arrival order so the UI
//! can paint rows immediately, then finish with the sorted `Done`.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::entry::{Entry, EntryKind, SortOrder, sort_entries_by};
use crate::jobs::CancelToken;

/// Messages a listing job sends, in order: zero or more `Chunk`s, then exactly
/// one `Done` or `Failed` (unless cancelled, in which case it just stops).
#[derive(Debug)]
pub enum ListingMsg {
    /// Newly read entries, unsorted, to append to what was already sent.
    Chunk(Vec<Entry>),
    /// The complete listing in display order; replaces all chunks.
    Done(Vec<Entry>),
    /// The folder could not be read at all.
    Failed(String),
}

/// When partial results are flushed to the UI.
#[derive(Clone, Copy, Debug)]
pub struct StreamTiming {
    /// A listing that finishes within this time is sent only once, sorted.
    pub first_chunk_after: Duration,
    /// After the first chunk, flush at most this often.
    pub chunk_interval: Duration,
}

impl Default for StreamTiming {
    fn default() -> Self {
        Self {
            first_chunk_after: Duration::from_millis(15),
            chunk_interval: Duration::from_millis(50),
        }
    }
}

/// Lists `dir` in name order with default timing. See [`list_dir_with`].
pub fn list_dir(dir: &Path, cancel: &CancelToken, sink: impl FnMut(ListingMsg)) {
    list_dir_sorted(dir, SortOrder::default(), cancel, sink);
}

/// Lists `dir` in `order` with default timing (folders sort by name when
/// sorting by size: their totals are not known here).
pub fn list_dir_sorted(
    dir: &Path,
    order: SortOrder,
    cancel: &CancelToken,
    sink: impl FnMut(ListingMsg),
) {
    list_dir_with(dir, order, cancel, StreamTiming::default(), sink);
}

/// Lists `dir`, calling `sink` with progress. Returns early, without a final
/// message, once `cancel` is set.
pub fn list_dir_with(
    dir: &Path,
    order: SortOrder,
    cancel: &CancelToken,
    timing: StreamTiming,
    mut sink: impl FnMut(ListingMsg),
) {
    let read = match fs::read_dir(dir) {
        Ok(read) => read,
        Err(err) => {
            if !cancel.is_cancelled() {
                sink(ListingMsg::Failed(err.to_string()));
            }
            return;
        }
    };

    let start = Instant::now();
    let mut entries = Vec::new();
    let mut sent = 0;
    let mut next_flush = start + timing.first_chunk_after;
    for item in read {
        if cancel.is_cancelled() {
            return;
        }
        let Ok(item) = item else { continue };
        entries.push(read_entry(&item));

        let now = Instant::now();
        if now >= next_flush {
            sink(ListingMsg::Chunk(entries[sent..].to_vec()));
            sent = entries.len();
            next_flush = now + timing.chunk_interval;
        }
    }

    if cancel.is_cancelled() {
        return;
    }
    sort_entries_by(&mut entries, order, &|_| None);
    if !cancel.is_cancelled() {
        sink(ListingMsg::Done(entries));
    }
}

/// Reads one entry. On Windows the metadata comes from the directory scan
/// itself, so this costs no extra system call except for symlinks.
fn read_entry(item: &fs::DirEntry) -> Entry {
    let name = item.file_name().to_string_lossy().into_owned();
    let own = item.metadata().ok();
    let is_symlink = item.file_type().is_ok_and(|t| t.is_symlink());
    let target = if is_symlink {
        fs::metadata(item.path()).ok()
    } else {
        own.clone()
    };

    let kind = match &target {
        Some(meta) if meta.is_dir() => EntryKind::Dir,
        Some(_) => EntryKind::File,
        None if is_symlink => EntryKind::BrokenLink,
        None => EntryKind::File,
    };
    let size = match &target {
        Some(meta) if !meta.is_dir() => meta.len(),
        _ => 0,
    };
    Entry {
        hidden: name.starts_with('.') || own.as_ref().is_some_and(has_hidden_attribute),
        modified: target.as_ref().and_then(|m| m.modified().ok()),
        name,
        kind,
        size,
        is_symlink,
    }
}

#[cfg(windows)]
fn has_hidden_attribute(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0
}

#[cfg(not(windows))]
fn has_hidden_attribute(_meta: &fs::Metadata) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn collect(dir: &Path, timing: StreamTiming) -> Vec<ListingMsg> {
        let mut msgs = Vec::new();
        list_dir_with(
            dir,
            SortOrder::default(),
            &CancelToken::new(),
            timing,
            |m| msgs.push(m),
        );
        msgs
    }

    fn fixture() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("src")).unwrap();
        fs::create_dir(tmp.path().join("Docs")).unwrap();
        fs::write(tmp.path().join("file10.txt"), "0123456789").unwrap();
        fs::write(tmp.path().join("file2.txt"), "ab").unwrap();
        fs::write(tmp.path().join(".hidden"), "").unwrap();
        tmp
    }

    #[test]
    fn small_folder_arrives_once_sorted() {
        let tmp = fixture();
        let msgs = collect(tmp.path(), StreamTiming::default());
        let [ListingMsg::Done(entries)] = msgs.as_slice() else {
            panic!("expected a single Done, got {msgs:?}");
        };
        let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Docs", "src", ".hidden", "file2.txt", "file10.txt"]);
    }

    #[test]
    fn entries_carry_kind_size_and_hidden() {
        let tmp = fixture();
        let msgs = collect(tmp.path(), StreamTiming::default());
        let ListingMsg::Done(entries) = &msgs[0] else {
            panic!()
        };
        let get = |n: &str| entries.iter().find(|e| e.name == n).unwrap();
        assert_eq!(get("src").kind, EntryKind::Dir);
        assert_eq!(get("src").size, 0);
        assert_eq!(get("file10.txt").kind, EntryKind::File);
        assert_eq!(get("file10.txt").size, 10);
        assert!(get("file10.txt").modified.is_some());
        assert!(get(".hidden").hidden);
        assert!(!get("file2.txt").hidden);
    }

    #[test]
    fn chunks_add_up_to_the_final_listing() {
        let tmp = tempfile::tempdir().unwrap();
        for i in 0..300 {
            fs::write(tmp.path().join(format!("f{i}")), "").unwrap();
        }
        let eager = StreamTiming {
            first_chunk_after: Duration::ZERO,
            chunk_interval: Duration::ZERO,
        };
        let msgs = collect(tmp.path(), eager);
        let (last, chunks) = msgs.split_last().unwrap();
        assert!(!chunks.is_empty(), "eager timing should stream chunks");

        let streamed: BTreeSet<String> = chunks
            .iter()
            .flat_map(|m| match m {
                ListingMsg::Chunk(v) => v.iter().map(|e| e.name.clone()).collect::<Vec<_>>(),
                other => panic!("unexpected {other:?} before Done"),
            })
            .collect();
        let ListingMsg::Done(done) = last else {
            panic!("last message must be Done")
        };
        let final_names: BTreeSet<String> = done.iter().map(|e| e.name.clone()).collect();
        assert_eq!(streamed, final_names);
        assert_eq!(done.len(), 300);
        assert_eq!(done[0].name, "f0");
        assert_eq!(done[299].name, "f299");
    }

    #[test]
    fn missing_folder_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let msgs = collect(&tmp.path().join("nope"), StreamTiming::default());
        assert!(matches!(msgs.as_slice(), [ListingMsg::Failed(_)]));
    }

    #[test]
    fn cancelled_job_sends_nothing() {
        let tmp = fixture();
        let cancel = CancelToken::new();
        cancel.cancel();
        let mut msgs = Vec::new();
        list_dir(tmp.path(), &cancel, |m| msgs.push(m));
        assert!(msgs.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn broken_symlinks_are_reported() {
        let tmp = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(tmp.path().join("missing"), tmp.path().join("dangling"))
            .unwrap();
        std::os::unix::fs::symlink(tmp.path(), tmp.path().join("loop")).unwrap();
        let msgs = collect(tmp.path(), StreamTiming::default());
        let ListingMsg::Done(entries) = &msgs[0] else {
            panic!()
        };
        let get = |n: &str| entries.iter().find(|e| e.name == n).unwrap();
        assert_eq!(get("dangling").kind, EntryKind::BrokenLink);
        assert!(get("dangling").is_symlink);
        assert_eq!(get("loop").kind, EntryKind::Dir);
    }

    /// Generates 100,000 files and checks that the first rows reach the UI
    /// fast. Slow to set up, so run it explicitly:
    /// `cargo test -p ferrite-core --release -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn first_chunk_of_100k_folder_is_fast() {
        let tmp = tempfile::tempdir().unwrap();
        crate::testdata::generate_flat_folder(tmp.path(), 100_000).unwrap();

        let start = Instant::now();
        let mut first = None;
        let mut total = 0;
        list_dir(tmp.path(), &CancelToken::new(), |m| match m {
            ListingMsg::Chunk(v) => {
                first.get_or_insert_with(|| start.elapsed());
                total += v.len();
            }
            ListingMsg::Done(v) => {
                first.get_or_insert_with(|| start.elapsed());
                assert_eq!(v.len(), 100_000);
            }
            ListingMsg::Failed(e) => panic!("{e}"),
        });
        let first = first.unwrap();
        println!(
            "first rows after {first:?} ({total} streamed), sorted listing after {:?}",
            start.elapsed()
        );
        assert!(
            first < Duration::from_millis(50),
            "first rows took {first:?}"
        );
    }
}
