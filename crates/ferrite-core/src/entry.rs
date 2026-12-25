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
    /// A protected operating system file (hidden and system on Windows).
    pub system: bool,
    pub is_symlink: bool,
    /// Cloud file state (OneDrive and other providers on Windows).
    pub cloud: crate::cloud::Cloud,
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

/// Sorts entries into display order (folders first, then by name).
pub fn sort_entries(entries: &mut [Entry]) {
    entries.sort_unstable_by(compare);
}

/// What a listing is sorted by.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum SortKey {
    #[default]
    Name,
    Size,
    Modified,
    /// The extension (folders by name).
    Type,
}

impl SortKey {
    /// The direction a key starts in: A–Z, largest first, newest first.
    pub fn default_descending(self) -> bool {
        matches!(self, SortKey::Size | SortKey::Modified)
    }

    pub fn label(self) -> &'static str {
        match self {
            SortKey::Name => "name",
            SortKey::Size => "size",
            SortKey::Modified => "modified",
            SortKey::Type => "type",
        }
    }
}

/// A sort key and direction. Folders always come before files.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(default)]
pub struct SortOrder {
    pub key: SortKey,
    pub descending: bool,
}

impl SortOrder {
    pub fn new(key: SortKey) -> Self {
        Self {
            key,
            descending: key.default_descending(),
        }
    }

    /// Choosing `key`: the same key again reverses the order; another key
    /// starts in its natural direction.
    pub fn choose(self, key: SortKey) -> Self {
        if self.key == key {
            Self {
                key,
                descending: !self.descending,
            }
        } else {
            Self::new(key)
        }
    }

    /// The plain name order everything starts with.
    pub fn is_default(self) -> bool {
        self == Self::default()
    }

    /// "size ↓"-style label for the status bar.
    pub fn label(self) -> String {
        let arrow = if self.descending { "↓" } else { "↑" };
        format!("{} {arrow}", self.key.label())
    }
}

/// Sorts `entries` by `order`. Folders come first; `dir_size` gives a
/// folder's total for size order (folders without one sort as empty). Ties
/// fall back to name order, so the order is total.
pub fn sort_entries_by(
    entries: &mut [Entry],
    order: SortOrder,
    dir_size: &dyn Fn(&Entry) -> Option<u64>,
) {
    if order.is_default() {
        sort_entries(entries);
        return;
    }
    let by_key = |a: &Entry, b: &Entry| -> Ordering {
        let ord = match order.key {
            SortKey::Name => natural_cmp(&a.name, &b.name),
            SortKey::Size => size_of(a, dir_size).cmp(&size_of(b, dir_size)),
            SortKey::Modified => a.modified.cmp(&b.modified),
            SortKey::Type if a.is_dir() => Ordering::Equal,
            SortKey::Type => natural_cmp(extension(&a.name), extension(&b.name)),
        };
        if order.descending { ord.reverse() } else { ord }
    };
    entries.sort_unstable_by(|a, b| {
        b.is_dir()
            .cmp(&a.is_dir())
            .then_with(|| by_key(a, b))
            .then_with(|| compare(a, b))
    });
}

fn size_of(e: &Entry, dir_size: &dyn Fn(&Entry) -> Option<u64>) -> u64 {
    if e.is_dir() {
        dir_size(e).unwrap_or(0)
    } else {
        e.size
    }
}

/// The extension used for type order: after the last dot, not counting a
/// leading one (`.bashrc` has none).
fn extension(name: &str) -> &str {
    match name.rfind('.') {
        Some(i) if i > 0 => &name[i + 1..],
        _ => "",
    }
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
            system: false,
            is_symlink: false,
            cloud: Default::default(),
        }
    }

    fn sorted_names(items: &[(&str, EntryKind)]) -> Vec<String> {
        let mut v: Vec<Entry> = items.iter().map(|(n, k)| entry(n, *k)).collect();
        sort_entries(&mut v);
        v.into_iter().map(|e| e.name).collect()
    }

    fn file(name: &str, size: u64, modified_secs: u64) -> Entry {
        Entry {
            size,
            modified: Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(modified_secs)),
            ..entry(name, EntryKind::File)
        }
    }

    fn names_by(entries: &[Entry], order: SortOrder) -> Vec<String> {
        let mut v = entries.to_vec();
        let dir_size = |e: &Entry| (e.name == "big-dir").then_some(1_000);
        sort_entries_by(&mut v, order, &dir_size);
        v.into_iter().map(|e| e.name).collect()
    }

    #[test]
    fn sorts_by_each_key_with_folders_first() {
        let items = vec![
            file("b.txt", 10, 300),
            file("a.rs", 30, 100),
            file("c.md", 20, 200),
            file("noext", 5, 50),
            entry("big-dir", EntryKind::Dir),
            entry("small-dir", EntryKind::Dir),
        ];
        let size = SortOrder::new(SortKey::Size);
        assert!(size.descending);
        assert_eq!(
            names_by(&items, size),
            ["big-dir", "small-dir", "a.rs", "c.md", "b.txt", "noext"]
        );
        assert_eq!(
            names_by(&items, size.choose(SortKey::Size)),
            ["small-dir", "big-dir", "noext", "b.txt", "c.md", "a.rs"]
        );
        assert_eq!(
            names_by(&items, SortOrder::new(SortKey::Modified)),
            ["big-dir", "small-dir", "b.txt", "c.md", "a.rs", "noext"]
        );
        assert_eq!(
            names_by(&items, SortOrder::new(SortKey::Type)),
            ["big-dir", "small-dir", "noext", "c.md", "a.rs", "b.txt"]
        );
        let name_desc = SortOrder::default().choose(SortKey::Name);
        assert_eq!(
            names_by(&items, name_desc),
            ["small-dir", "big-dir", "noext", "c.md", "b.txt", "a.rs"]
        );
    }

    #[test]
    fn choosing_a_key_and_labels() {
        let o = SortOrder::default();
        assert!(o.is_default());
        assert_eq!(o.choose(SortKey::Size).label(), "size ↓");
        assert_eq!(o.choose(SortKey::Name).label(), "name ↓");
        assert_eq!(extension(".bashrc"), "");
        assert_eq!(extension("archive.tar.gz"), "gz");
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
