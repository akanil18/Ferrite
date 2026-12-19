//! Directory entries and their display order.

use std::cmp::Ordering;
use std::time::SystemTime;

/// What kind of thing an entry is, with symlinks resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EntryKind {
    Dir,
    File,
    /// A symlink whose target is missing or unreadable.
    BrokenLink,
}

/// One item in a directory listing. The full path is `dir.join(&name)`;
/// it is not stored, to keep 100,000-entry listings small.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub kind: EntryKind,
    /// Size in bytes (0 for folders).
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// Dotfile, or carries the hidden attribute on Windows.
    pub hidden: bool,
    pub is_symlink: bool,
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        self.kind == EntryKind::Dir
    }
}

/// Display order: folders first, then natural, case-insensitive name order
/// (`file2` before `file10`), with exact name as the final tie-breaker so the
/// order is total and stable.
pub fn compare(a: &Entry, b: &Entry) -> Ordering {
    b.is_dir()
        .cmp(&a.is_dir())
        .then_with(|| natural_cmp(&a.name, &b.name))
        .then_with(|| a.name.cmp(&b.name))
}

/// Sorts entries into display order.
pub fn sort_entries(entries: &mut [Entry]) {
    entries.sort_unstable_by(compare);
}

/// Case-insensitive comparison that orders runs of digits by numeric value.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let ord = cmp_digit_runs(&take_digits(&mut a), &take_digits(&mut b));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(x), Some(y)) => {
                let ord = fold(x).cmp(&fold(y));
                if ord != Ordering::Equal {
                    return ord;
                }
                a.next();
                b.next();
            }
        }
    }
}

fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn take_digits(it: &mut std::iter::Peekable<std::str::Chars<'_>>) -> String {
    let mut run = String::new();
    while let Some(c) = it.next_if(char::is_ascii_digit) {
        run.push(c);
    }
    run
}

/// Compares two digit strings by value without overflowing; on equal value
/// the one with fewer leading zeros comes first.
fn cmp_digit_runs(a: &str, b: &str) -> Ordering {
    let (ta, tb) = (a.trim_start_matches('0'), b.trim_start_matches('0'));
    ta.len()
        .cmp(&tb.len())
        .then_with(|| ta.cmp(tb))
        .then_with(|| a.len().cmp(&b.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, kind: EntryKind) -> Entry {
        Entry {
            name: name.to_owned(),
            kind,
            size: 0,
            modified: None,
            hidden: false,
            is_symlink: false,
        }
    }

    fn sorted_names(items: &[(&str, EntryKind)]) -> Vec<String> {
        let mut v: Vec<Entry> = items.iter().map(|(n, k)| entry(n, *k)).collect();
        sort_entries(&mut v);
        v.into_iter().map(|e| e.name).collect()
    }

    #[test]
    fn folders_come_before_files() {
        use EntryKind::*;
        let names = sorted_names(&[
            ("a.txt", File),
            ("zeta", Dir),
            ("B", Dir),
            ("link", BrokenLink),
        ]);
        assert_eq!(names, ["B", "zeta", "a.txt", "link"]);
    }

    #[test]
    fn names_sort_case_insensitively() {
        use EntryKind::File;
        let names = sorted_names(&[("banana", File), ("Apple", File), ("cherry", File)]);
        assert_eq!(names, ["Apple", "banana", "cherry"]);
    }

    #[test]
    fn numbers_sort_by_value() {
        use EntryKind::File;
        let names = sorted_names(&[("file10", File), ("file2", File), ("file1", File)]);
        assert_eq!(names, ["file1", "file2", "file10"]);
    }

    #[test]
    fn huge_numbers_do_not_overflow() {
        let big = "x99999999999999999999999999999";
        let bigger = "x100000000000000000000000000000";
        assert_eq!(natural_cmp(big, bigger), Ordering::Less);
    }

    #[test]
    fn leading_zeros_tie_break_deterministically() {
        assert_eq!(natural_cmp("a01", "a1"), Ordering::Greater);
        assert_eq!(natural_cmp("a1", "a01"), Ordering::Less);
        assert_eq!(natural_cmp("a007", "a8"), Ordering::Less);
    }

    #[test]
    fn prefixes_sort_first() {
        assert_eq!(natural_cmp("abc", "abcd"), Ordering::Less);
        assert_eq!(natural_cmp("", "a"), Ordering::Less);
        assert_eq!(natural_cmp("same", "same"), Ordering::Equal);
    }

    #[test]
    fn case_only_differences_still_have_a_total_order() {
        let (a, b) = (
            entry("README", EntryKind::File),
            entry("readme", EntryKind::File),
        );
        assert_ne!(compare(&a, &b), Ordering::Equal);
        assert_eq!(compare(&a, &b), compare(&b, &a).reverse());
    }

    #[test]
    fn unicode_names_fold_case() {
        assert_eq!(natural_cmp("Éclair", "éclair"), Ordering::Equal);
        assert_eq!(natural_cmp("ärger", "Zebra"), Ordering::Greater);
    }
}
