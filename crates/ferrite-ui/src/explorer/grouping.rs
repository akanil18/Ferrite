//! View modes (Miller columns, a details list, a thumbnail grid) and
//! **Group by** for the list and grid: entries are ordered by group (keeping
//! the sort order inside each group), and [`Groups`] maps display rows,
//! headers included, to entries so the views stay virtualized.

use ferrite_core::entry::Entry;

/// How the current folder is shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ViewMode {
    /// Parent, current and child columns (the design's default).
    #[default]
    Columns,
    /// One wide list with column headers and detail columns.
    List,
    /// Thumbnails in a grid.
    Grid,
}

impl ViewMode {
    pub fn id(self) -> &'static str {
        match self {
            ViewMode::Columns => "columns",
            ViewMode::List => "list",
            ViewMode::Grid => "grid",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        [ViewMode::Columns, ViewMode::List, ViewMode::Grid]
            .into_iter()
            .find(|v| v.id() == id)
    }
}

/// What the list and grid group by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GroupBy {
    #[default]
    None,
    Type,
    Modified,
    Size,
    Kind,
}

impl GroupBy {
    pub const ALL: [GroupBy; 5] = [
        GroupBy::None,
        GroupBy::Type,
        GroupBy::Modified,
        GroupBy::Size,
        GroupBy::Kind,
    ];

    pub fn id(self) -> &'static str {
        match self {
            GroupBy::None => "none",
            GroupBy::Type => "type",
            GroupBy::Modified => "modified",
            GroupBy::Size => "size",
            GroupBy::Kind => "kind",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        GroupBy::ALL.into_iter().find(|g| g.id() == id)
    }

    pub fn title(self) -> &'static str {
        match self {
            GroupBy::None => "no groups",
            GroupBy::Type => "type",
            GroupBy::Modified => "date modified",
            GroupBy::Size => "size",
            GroupBy::Kind => "kind",
        }
    }

    /// The next grouping, for the cycling key.
    pub fn next(self) -> Self {
        let i = GroupBy::ALL.iter().position(|g| *g == self).unwrap_or(0);
        GroupBy::ALL[(i + 1) % GroupBy::ALL.len()]
    }
}

const DAY: i64 = 86_400;
const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
const GIB: u64 = 1024 * MIB;

fn extension(name: &str) -> Option<String> {
    std::path::Path::new(name)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
}

/// Where `entry` goes: an order key and the group's title. `today` is the
/// start of the local day (unix seconds).
pub fn key(entry: &Entry, by: GroupBy, today: i64) -> (u8, String, String) {
    let folders = || (0, String::new(), "Folders".to_owned());
    match by {
        GroupBy::None => (0, String::new(), String::new()),
        GroupBy::Type if entry.is_dir() => folders(),
        GroupBy::Type => match extension(&entry.name) {
            Some(ext) => (1, ext.clone(), format!("{} files", ext.to_uppercase())),
            None => (2, String::new(), "Files without an extension".to_owned()),
        },
        GroupBy::Kind if entry.is_dir() => folders(),
        GroupBy::Kind => {
            let ext = extension(&entry.name).unwrap_or_default();
            let kind = ferrite_index::sizes::category(&ext);
            let rank = if kind == "Other" { 2 } else { 1 };
            (rank, kind.to_owned(), kind.to_owned())
        }
        GroupBy::Size if entry.is_dir() => folders(),
        GroupBy::Size => {
            let (rank, title) = match entry.size {
                s if s >= GIB => (1, "Huge (over 1 GB)"),
                s if s >= 128 * MIB => (2, "Large (128 MB – 1 GB)"),
                s if s >= MIB => (3, "Medium (1 – 128 MB)"),
                s if s >= 16 * KIB => (4, "Small (16 KB – 1 MB)"),
                0 => (6, "Empty"),
                _ => (5, "Tiny (under 16 KB)"),
            };
            (rank, String::new(), title.to_owned())
        }
        GroupBy::Modified => {
            let secs = entry.modified.and_then(|m| {
                m.duration_since(std::time::UNIX_EPOCH)
                    .ok()
                    .map(|d| d.as_secs() as i64)
            });
            let (rank, title) = match secs {
                None => (7, "Date unknown"),
                Some(t) if t >= today + DAY => (0, "Later"),
                Some(t) if t >= today => (1, "Today"),
                Some(t) if t >= today - DAY => (2, "Yesterday"),
                Some(t) if t >= today - 6 * DAY => (3, "Earlier this week"),
                Some(t) if t >= today - 30 * DAY => (4, "Earlier this month"),
                Some(t) if t >= today - 365 * DAY => (5, "Earlier this year"),
                Some(_) => (6, "Older"),
            };
            (rank, String::new(), title.to_owned())
        }
    }
}

/// Orders `entries` by group, keeping their order inside each group.
pub fn sort_grouped(entries: &mut [Entry], by: GroupBy, today: i64) {
    if by == GroupBy::None {
        return;
    }
    entries.sort_by_cached_key(|e| {
        let (rank, sub, _) = key(e, by, today);
        (rank, sub)
    });
}

/// Group headers in a grouped folder: where each group starts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Groups {
    /// First entry of each group, ascending (the first is 0).
    starts: Vec<usize>,
    labels: Vec<String>,
    /// How many entries the groups were built for.
    pub entries: usize,
    /// The folder they belong to.
    pub dir: Option<std::path::PathBuf>,
}

/// One display row: a group header or an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    Header(usize),
    Entry(usize),
}

impl Groups {
    /// Headers for `entries`, which must already be in group order.
    pub fn build(entries: &[Entry], by: GroupBy, today: i64) -> Self {
        let mut groups = Groups {
            entries: entries.len(),
            ..Groups::default()
        };
        let mut last: Option<(u8, String)> = None;
        for (i, e) in entries.iter().enumerate() {
            let (rank, sub, label) = key(e, by, today);
            if last.as_ref() != Some(&(rank, sub.clone())) {
                groups.starts.push(i);
                groups.labels.push(label);
                last = Some((rank, sub));
            }
        }
        groups
    }

    /// Display rows: entries plus one header per group.
    pub fn rows(&self) -> usize {
        self.entries + self.starts.len()
    }

    pub fn label(&self, header: usize) -> &str {
        self.labels.get(header).map_or("", String::as_str)
    }

    /// What display row `row` shows.
    pub fn at(&self, row: usize) -> Slot {
        // Header k sits at display row starts[k] + k, which grows with k:
        // find how many headers sit at or above `row`.
        let (mut lo, mut hi) = (0, self.starts.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.starts[mid] + mid <= row {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let k = lo;
        match k.checked_sub(1) {
            None => Slot::Entry(row),
            Some(k) if self.starts[k] + k == row => Slot::Header(k),
            Some(k) => Slot::Entry(row - (k + 1)),
        }
    }

    /// The display row of entry `index`.
    pub fn row_of(&self, index: usize) -> usize {
        index + self.starts.partition_point(|&s| s <= index)
    }

    /// Entries in each group, in order: `(header, first, end)`.
    pub fn spans(&self) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
        (0..self.starts.len()).map(|k| {
            let end = self.starts.get(k + 1).copied().unwrap_or(self.entries);
            (k, self.starts[k], end)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrite_core::entry::EntryKind;
    use std::time::{Duration, UNIX_EPOCH};

    fn file(name: &str, size: u64, modified: i64) -> Entry {
        Entry {
            name: name.into(),
            kind: EntryKind::File,
            size,
            modified: Some(UNIX_EPOCH + Duration::from_secs(modified as u64)),
            hidden: false,
            system: false,
            is_symlink: false,
            cloud: Default::default(),
        }
    }

    fn folder(name: &str) -> Entry {
        Entry {
            kind: EntryKind::Dir,
            ..file(name, 0, 0)
        }
    }

    #[test]
    fn groups_by_type_keep_the_sort_inside_each_group() {
        let mut entries = vec![
            file("b.txt", 1, 0),
            folder("src"),
            file("a.pdf", 1, 0),
            file("a.txt", 1, 0),
            file("Makefile", 1, 0),
        ];
        sort_grouped(&mut entries, GroupBy::Type, 0);
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["src", "a.pdf", "b.txt", "a.txt", "Makefile"]);
        let groups = Groups::build(&entries, GroupBy::Type, 0);
        let labels: Vec<&str> = (0..4).map(|k| groups.label(k)).collect();
        assert_eq!(
            labels,
            [
                "Folders",
                "PDF files",
                "TXT files",
                "Files without an extension"
            ]
        );
    }

    #[test]
    fn display_rows_map_to_headers_and_entries() {
        let mut entries = vec![
            folder("a"),
            folder("b"),
            file("c.md", 1, 0),
            file("d", 1, 0),
        ];
        sort_grouped(&mut entries, GroupBy::Type, 0);
        let g = Groups::build(&entries, GroupBy::Type, 0);
        // Folders: a b | MD files: c.md | no extension: d
        assert_eq!(g.rows(), 7);
        let slots: Vec<Slot> = (0..g.rows()).map(|r| g.at(r)).collect();
        use Slot::*;
        assert_eq!(
            slots,
            [
                Header(0),
                Entry(0),
                Entry(1),
                Header(1),
                Entry(2),
                Header(2),
                Entry(3)
            ]
        );
        for i in 0..entries.len() {
            assert_eq!(g.at(g.row_of(i)), Entry(i));
        }
        let spans: Vec<_> = g.spans().collect();
        assert_eq!(spans, [(0, 0, 2), (1, 2, 3), (2, 3, 4)]);
    }

    #[test]
    fn dates_sizes_and_kinds() {
        let today = 1000 * DAY;
        let k = |e: &Entry, by| key(e, by, today).2;
        assert_eq!(k(&file("a", 1, today + 5), GroupBy::Modified), "Today");
        assert_eq!(k(&file("a", 1, today - 5), GroupBy::Modified), "Yesterday");
        assert_eq!(
            k(&file("a", 1, today - 3 * DAY), GroupBy::Modified),
            "Earlier this week"
        );
        assert_eq!(k(&file("a", 1, 0), GroupBy::Modified), "Older");
        assert_eq!(k(&file("a", 0, 0), GroupBy::Size), "Empty");
        assert_eq!(k(&file("a", 2 * GIB, 0), GroupBy::Size), "Huge (over 1 GB)");
        assert_eq!(k(&file("a.JPG", 1, 0), GroupBy::Kind), "Images");
        assert_eq!(k(&folder("x"), GroupBy::Kind), "Folders");
        assert_eq!(GroupBy::Kind.next(), GroupBy::None);
        assert_eq!(ViewMode::from_id("list"), Some(ViewMode::List));
    }
}
