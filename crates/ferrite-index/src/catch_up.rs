//! Bringing a saved index up to date: the change journals say which folders
//! changed since it was saved, and only those are listed again.

use std::collections::{BTreeSet, HashMap};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use ferrite_core::change_journal::{self, Mark};
use ferrite_core::jobs::CancelToken;
use rayon::prelude::*;

use crate::crawl::{self, CrawlOptions};
use crate::index::{Index, Record};

/// What is in the folders that changed.
pub(crate) struct Changes {
    /// `None` for a folder that can't be read.
    pub folders: Vec<(PathBuf, Option<Vec<Record>>)>,
    /// The journals' new positions.
    pub marks: Vec<Mark>,
}

/// The journal position of every root's drive. Nothing if any root has none
/// (then the next start has to crawl) or the index is not saved.
pub(crate) fn marks_for(options: &CrawlOptions) -> Vec<Mark> {
    let mut marks: Vec<Mark> = Vec::new();
    if options.cache.is_none() {
        return marks;
    }
    for root in &options.roots {
        let Some(mark) = change_journal::mark(root) else {
            return Vec::new();
        };
        if !marks.iter().any(|m| m.drive == mark.drive) {
            marks.push(mark);
        }
    }
    marks
}

/// Lists every indexed folder that changed since `marks`; `None` when the
/// journals can't tell.
pub(crate) fn changes_since(
    marks: &[Mark],
    options: &CrawlOptions,
    stop: &CancelToken,
) -> Option<Changes> {
    let now = marks_for(options);
    if marks.is_empty() || now.len() != marks.len() {
        return None;
    }
    let mut changed = Vec::new();
    for mark in marks {
        changed.extend(change_journal::changed_folders(mark)?);
    }
    changed.retain(|dir| !options.is_skipped(&dir.join("x")));
    let folders = crate::pool::background().install(|| {
        changed
            .into_par_iter()
            .filter(|_| !stop.is_cancelled())
            .map(|dir| {
                let records = crawl::list(&dir);
                (dir, records)
            })
            .collect()
    });
    Some(Changes {
        folders,
        marks: now,
    })
}

/// Compares the folders' listings with `index` and updates it. Returns the
/// folders that are new, which still have to be crawled.
pub(crate) fn merge(
    index: &mut Index,
    folders: Vec<(PathBuf, Option<Vec<Record>>)>,
) -> BTreeSet<PathBuf> {
    let listed = folders.len();
    let ids: Vec<Option<u32>> = {
        let paths: Vec<&Path> = folders.iter().map(|(dir, _)| dir.as_path()).collect();
        index.find_all(&paths)
    };
    let children = index.children(&ids.iter().flatten().copied().collect());
    let mut gone = Vec::new();
    let mut fresh = Vec::new();
    let mut new_folders = BTreeSet::new();
    for ((dir, records), id) in folders.into_iter().zip(ids) {
        // An unknown folder is new; its parent changed too.
        let Some(id) = id else { continue };
        let Some(records) = records else {
            if is_gone(&dir) {
                gone.push(dir);
            }
            continue;
        };
        let known = children.get(&id).map_or(&[][..], Vec::as_slice);
        let mut before: HashMap<&str, bool> = known
            .iter()
            .map(|&c| (index.name(c), index.is_dir(c)))
            .collect();
        for r in records {
            let was_dir = before.remove(r.name());
            if r.is_dir && was_dir != Some(true) {
                if was_dir.is_some() {
                    gone.push(r.path_buf()); // it was a file
                }
                new_folders.insert(r.path_buf());
            } else {
                fresh.push(r);
            }
        }
        gone.extend(before.keys().map(|name| dir.join(name)));
    }
    log::info!(
        "caught up: {listed} folders changed, {} entries gone, {} new folders",
        gone.len(),
        new_folders.len()
    );
    index.update(&gone, fresh);
    new_folders
}

/// Whether nothing is at `path` any more. Something we may not look at is
/// still there.
pub(crate) fn is_gone(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_err_and(|e| e.kind() != ErrorKind::PermissionDenied)
}
