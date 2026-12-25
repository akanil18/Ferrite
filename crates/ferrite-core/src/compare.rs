//! Comparing two folders' listings (the two panes): which names are only on
//! one side, and which files differ in size or modification time.

use std::collections::HashMap;
use std::time::SystemTime;

use crate::entry::Entry;

/// How an entry differs from its namesake on the other side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Diff {
    /// No entry of that name on the other side.
    OnlyHere,
    /// A file modified later than the other side's.
    Newer,
    /// A file modified earlier than the other side's.
    Older,
    /// Same time, different size (or a file against a folder).
    Different,
}

/// Times this close count as equal (FAT keeps 2-second times).
const SLACK_SECS: u64 = 2;

/// The differences of `left` against `right` and of `right` against
/// `left`, by name (letter case ignored on Windows). Equal entries are left
/// out. Folders are compared by presence only.
pub fn compare(left: &[Entry], right: &[Entry]) -> (HashMap<String, Diff>, HashMap<String, Diff>) {
    let key = |name: &str| {
        if cfg!(windows) {
            name.to_lowercase()
        } else {
            name.to_owned()
        }
    };
    let index = |entries: &[Entry]| -> HashMap<String, usize> {
        entries
            .iter()
            .enumerate()
            .map(|(i, e)| (key(&e.name), i))
            .collect()
    };
    let (by_left, by_right) = (index(left), index(right));
    let side = |mine: &[Entry], theirs: &[Entry], other: &HashMap<String, usize>| {
        mine.iter()
            .filter_map(|e| {
                let diff = match other.get(&key(&e.name)) {
                    None => Diff::OnlyHere,
                    Some(&j) => differ(e, &theirs[j])?,
                };
                Some((e.name.clone(), diff))
            })
            .collect()
    };
    (side(left, right, &by_right), side(right, left, &by_left))
}

/// How `a` differs from `b`, which has the same name; `None` when equal.
fn differ(a: &Entry, b: &Entry) -> Option<Diff> {
    if a.is_dir() != b.is_dir() {
        return Some(Diff::Different);
    }
    if a.is_dir() {
        return None;
    }
    let secs = |t: Option<SystemTime>| {
        t.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
    };
    match (secs(a.modified), secs(b.modified)) {
        (Some(x), Some(y)) if x > y + SLACK_SECS => Some(Diff::Newer),
        (Some(x), Some(y)) if y > x + SLACK_SECS => Some(Diff::Older),
        _ if a.size != b.size => Some(Diff::Different),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::EntryKind;
    use std::time::Duration;

    fn entry(name: &str, size: u64, secs: u64, dir: bool) -> Entry {
        Entry {
            name: name.into(),
            kind: if dir { EntryKind::Dir } else { EntryKind::File },
            size,
            modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs)),
            hidden: false,
            system: false,
            is_symlink: false,
            cloud: Default::default(),
        }
    }

    #[test]
    fn finds_missing_newer_older_and_different() {
        let left = [
            entry("same.txt", 10, 1000, false),
            entry("new.txt", 10, 2000, false),
            entry("old.txt", 10, 1000, false),
            entry("size.txt", 10, 1000, false),
            entry("fat.txt", 10, 1001, false),
            entry("only-left", 0, 0, true),
            entry("docs", 0, 5, true),
            entry("clash", 0, 5, true),
        ];
        let right = [
            entry("same.txt", 10, 1000, false),
            entry("new.txt", 10, 1000, false),
            entry("old.txt", 10, 3000, false),
            entry("size.txt", 99, 1000, false),
            entry("fat.txt", 10, 1000, false),
            entry("only-right.md", 1, 1, false),
            entry("docs", 0, 99, true),
            entry("clash", 1, 5, false),
        ];
        let (l, r) = compare(&left, &right);
        let get = |m: &HashMap<String, Diff>, k: &str| m.get(k).copied();
        assert_eq!(get(&l, "same.txt"), None);
        assert_eq!(get(&l, "fat.txt"), None, "within two seconds");
        assert_eq!(get(&l, "docs"), None, "folders by presence");
        assert_eq!(get(&l, "new.txt"), Some(Diff::Newer));
        assert_eq!(get(&r, "new.txt"), Some(Diff::Older));
        assert_eq!(get(&l, "old.txt"), Some(Diff::Older));
        assert_eq!(get(&l, "size.txt"), Some(Diff::Different));
        assert_eq!(get(&l, "only-left"), Some(Diff::OnlyHere));
        assert_eq!(get(&r, "only-right.md"), Some(Diff::OnlyHere));
        assert_eq!(get(&l, "clash"), Some(Diff::Different));
        assert_eq!(l.len(), 5);
        assert_eq!(r.len(), 5);
    }
}
