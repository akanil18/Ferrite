//! Streaming directory listing. Runs on a worker thread, never the UI thread.
//!
//! Folders that list quickly produce a single sorted [`ListingMsg::Done`].
//! Big folders first stream [`ListingMsg::Chunk`]s in arrival order so the UI
//! can paint rows immediately, then finish with the sorted `Done`.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::entry::{Entry, EntryKind, SortOrder, sort_entries_by};

/// What a listing includes, and its order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListOptions {
    pub sort: SortOrder,
    /// Include hidden entries (dotfiles, the hidden attribute).
    pub show_hidden: bool,
    /// Include protected operating system files (hidden and system).
    pub show_system: bool,
}

impl Default for ListOptions {
    /// Name order; hidden and system entries left out, as file managers do.
    fn default() -> Self {
        Self {
            sort: SortOrder::default(),
            show_hidden: false,
            show_system: false,
        }
    }
}

impl ListOptions {
    /// Everything, in name order.
    pub fn all() -> Self {
        Self {
            show_hidden: true,
            show_system: true,
            ..Self::default()
        }
    }

    /// Whether `entry` is listed.
    pub fn shows(&self, entry: &Entry) -> bool {
        if entry.system {
            self.show_system && self.show_hidden
        } else {
            !entry.hidden || self.show_hidden
        }
    }
}
use crate::jobs::CancelToken;

/// Messages a listing job sends, in order: zero or more `Chunk`s, then exactly
/// one `Done` or `Failed` (unless cancelled, in which case it just stops).
#[derive(Debug)]
pub enum ListingMsg {
    /// Newly read entries, unsorted, to append to what was already sent.
    Chunk(Vec<Entry>),
    /// How many entries the options left out (sent just before `Done`).
    Hidden(usize),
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

/// Lists everything in `dir` in name order with default timing. See
/// [`list_dir_with`].
pub fn list_dir(dir: &Path, cancel: &CancelToken, sink: impl FnMut(ListingMsg)) {
    list_dir_opts(dir, ListOptions::all(), None, cancel, sink);
}

/// Lists `dir` with `opts` and default timing (folders sort by name when
/// sorting by size: their totals are not known here). `keep` is listed even
/// if the options would leave it out: the hidden folder the user is in, or
/// a hidden file they asked to see.
pub fn list_dir_opts(
    dir: &Path,
    opts: ListOptions,
    keep: Option<&str>,
    cancel: &CancelToken,
    sink: impl FnMut(ListingMsg),
) {
    list_dir_with(dir, opts, keep, cancel, StreamTiming::default(), sink);
}

/// Lists `dir`, calling `sink` with progress. Returns early, without a final
/// message, once `cancel` is set.
pub fn list_dir_with(
    dir: &Path,
    opts: ListOptions,
    keep: Option<&str>,
    cancel: &CancelToken,
    timing: StreamTiming,
    mut sink: impl FnMut(ListingMsg),
) {
    if let Some(listed) = crate::remote::list(dir, cancel) {
        return list_whole(listed.map_err(|e| e.to_string()), opts, keep, cancel, sink);
    }
    let read = match fs::read_dir(dir) {
        Ok(read) => read,
        // `\\server` alone: its shared folders.
        Err(_) if let Some(shares) = crate::shares::list_server(dir) => {
            if !cancel.is_cancelled() {
                match shares {
                    Ok(mut entries) => {
                        sort_entries_by(&mut entries, opts.sort, &|_| None);
                        sink(ListingMsg::Hidden(0));
                        sink(ListingMsg::Done(entries));
                    }
                    Err(err) => sink(ListingMsg::Failed(err)),
                }
            }
            return;
        }
        Err(_) if let Some((archive, inner)) = crate::archive::split(dir) => {
            return list_archive(&archive, &inner, opts, keep, cancel, sink);
        }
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
    let mut left_out = 0;
    let mut next_flush = start + timing.first_chunk_after;
    for item in read {
        if cancel.is_cancelled() {
            return;
        }
        let Ok(item) = item else { continue };
        let entry = read_entry(&item);
        if !opts.shows(&entry) && keep != Some(entry.name.as_str()) {
            left_out += 1;
            continue;
        }
        entries.push(entry);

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
    sort_entries_by(&mut entries, opts.sort, &|_| None);
    if !cancel.is_cancelled() {
        sink(ListingMsg::Hidden(left_out));
        sink(ListingMsg::Done(entries));
    }
}

/// Lists the folder `inner` of an archive (read from the archive itself).
fn list_archive(
    archive: &Path,
    inner: &str,
    opts: ListOptions,
    keep: Option<&str>,
    cancel: &CancelToken,
    mut sink: impl FnMut(ListingMsg),
) {
    let listed = crate::archive::items(archive).map(|items| crate::archive::list(&items, inner));
    if cancel.is_cancelled() {
        return;
    }
    let all = match listed {
        Ok(Some(all)) => all,
        Ok(None) => {
            return sink(ListingMsg::Failed(format!(
                "{inner} is not a folder in the archive"
            )));
        }
        Err(e) => return sink(ListingMsg::Failed(format!("Can't read the archive: {e}"))),
    };
    list_whole(Ok(all), opts, keep, cancel, sink);
}

/// Sends a listing that arrived in one piece.
fn list_whole(
    listed: Result<Vec<Entry>, String>,
    opts: ListOptions,
    keep: Option<&str>,
    cancel: &CancelToken,
    mut sink: impl FnMut(ListingMsg),
) {
    if cancel.is_cancelled() {
        return;
    }
    let all = match listed {
        Ok(all) => all,
        Err(err) => return sink(ListingMsg::Failed(err)),
    };
    let total = all.len();
    let mut entries: Vec<Entry> = all
        .into_iter()
        .filter(|e| opts.shows(e) || keep == Some(e.name.as_str()))
        .collect();
    let left_out = total - entries.len();
    sort_entries_by(&mut entries, opts.sort, &|_| None);
    sink(ListingMsg::Hidden(left_out));
    sink(ListingMsg::Done(entries));
}

/// Reads one entry. On Windows the metadata comes from the directory scan
/// itself, so this costs no extra system call except for symlinks.
pub(crate) fn read_entry(item: &fs::DirEntry) -> Entry {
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
    let attributes = own.as_ref().map_or(0, file_attributes);
    Entry {
        hidden: name.starts_with('.') || attributes & FILE_ATTRIBUTE_HIDDEN != 0,
        system: attributes & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM)
            == FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM,
        modified: target.as_ref().and_then(|m| m.modified().ok()),
        name,
        kind,
        size,
        is_symlink,
        cloud: crate::cloud::Cloud::from_attributes(attributes),
    }
}

const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;

/// Windows file attributes (none elsewhere).
#[cfg(windows)]
fn file_attributes(meta: &fs::Metadata) -> u32 {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes()
}

#[cfg(not(windows))]
fn file_attributes(_meta: &fs::Metadata) -> u32 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn a_bare_server_lists_its_shares() {
        let mut last = None;
        list_dir(Path::new(r"\\localhost"), &CancelToken::new(), |m| {
            last = Some(m)
        });
        match last {
            Some(ListingMsg::Done(entries)) => {
                assert!(entries.iter().all(|e| e.is_dir() && !e.name.ends_with('$')))
            }
            // No Server service: the message names the server.
            Some(ListingMsg::Failed(text)) => assert!(text.contains("localhost"), "{text}"),
            _ => panic!("no answer"),
        }
    }

    #[test]
    fn lists_folders_inside_archives() {
        use std::io::Write;
        let tmp = tempfile::tempdir().unwrap();
        let z = tmp.path().join("pack.zip");
        let mut zip = zip::ZipWriter::new(fs::File::create(&z).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        for name in ["b.txt", "docs/a.md", "docs/.hidden"] {
            zip.start_file(name, opts).unwrap();
            zip.write_all(b"x").unwrap();
        }
        zip.finish().unwrap();
        let listed = |dir: &Path| {
            let mut out = Vec::new();
            list_dir_opts(
                dir,
                ListOptions::default(),
                None,
                &CancelToken::new(),
                |m| {
                    if let ListingMsg::Done(e) = m {
                        out = e.into_iter().map(|e| e.name).collect();
                    }
                },
            );
            out
        };
        assert_eq!(listed(&z), ["docs", "b.txt"]);
        assert_eq!(listed(&z.join("docs")), ["a.md"]);
    }
    use std::collections::BTreeSet;

    fn collect(dir: &Path, timing: StreamTiming) -> Vec<ListingMsg> {
        let mut msgs = Vec::new();
        list_dir_with(
            dir,
            ListOptions::all(),
            None,
            &CancelToken::new(),
            timing,
            |m| {
                if !matches!(m, ListingMsg::Hidden(_)) {
                    msgs.push(m);
                }
            },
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
    fn options_leave_out_hidden_entries_and_count_them() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("shown.txt"), "").unwrap();
        fs::write(tmp.path().join(".dotfile"), "").unwrap();
        fs::create_dir(tmp.path().join(".git")).unwrap();
        let run = |opts: ListOptions, keep: Option<&str>| {
            let mut msgs = Vec::new();
            list_dir_opts(tmp.path(), opts, keep, &CancelToken::new(), |m| {
                msgs.push(m)
            });
            let hidden = msgs.iter().find_map(|m| match m {
                ListingMsg::Hidden(n) => Some(*n),
                _ => None,
            });
            let Some(ListingMsg::Done(entries)) = msgs.last() else {
                panic!("no Done");
            };
            let names: Vec<String> = entries.iter().map(|e| e.name.clone()).collect();
            (names, hidden)
        };
        assert_eq!(
            run(ListOptions::default(), None),
            (vec!["shown.txt".to_owned()], Some(2))
        );
        let all = ListOptions {
            show_hidden: true,
            ..ListOptions::default()
        };
        assert_eq!(run(all, None).0, [".git", ".dotfile", "shown.txt"]);
        assert_eq!(run(all, None).1, Some(0));
        // The folder the user is in stays listed even when hidden.
        let kept = run(ListOptions::default(), Some(".git"));
        assert_eq!(
            kept,
            (vec![".git".to_owned(), "shown.txt".to_owned()], Some(1))
        );
    }

    #[test]
    fn system_files_need_both_switches() {
        let system = Entry {
            name: "pagefile.sys".into(),
            kind: EntryKind::File,
            size: 0,
            modified: None,
            hidden: true,
            system: true,
            is_symlink: false,
            cloud: Default::default(),
        };
        let hidden_only = ListOptions {
            show_hidden: true,
            ..ListOptions::default()
        };
        assert!(!hidden_only.shows(&system));
        assert!(ListOptions::all().shows(&system));
        assert!(!ListOptions::default().shows(&system));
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
            ListingMsg::Hidden(_) => {}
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
