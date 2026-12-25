//! Space history: compact snapshots of folder sizes (each child's total),
//! kept in `space_history.toml`, so the disk map can show what grew or
//! shrank since last time. At most one snapshot a day per folder, the
//! newest few per folder, and a bounded number of folders.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Snapshots kept per folder.
pub const KEEP: usize = 3;
/// Folders remembered (the least recently measured are dropped).
pub const MAX_FOLDERS: usize = 200;
/// Children kept per snapshot (the biggest).
pub const MAX_CHILDREN: usize = 400;
/// A folder gets a new snapshot at most this often (seconds).
pub const EVERY: i64 = 24 * 3600;
/// A snapshot this recent is not "last time" yet (seconds).
const FRESH: i64 = 3600;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// Unix seconds.
    pub time: i64,
    /// Child name -> total bytes.
    pub sizes: BTreeMap<String, u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderHistory {
    pub dir: String,
    /// Oldest first.
    pub snapshots: Vec<Snapshot>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceHistory {
    #[serde(default)]
    pub folder: Vec<FolderHistory>,
}

impl SpaceHistory {
    pub fn from_toml(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| e.to_string())
    }

    pub fn to_toml(&self) -> String {
        toml::to_string(self).unwrap_or_default()
    }

    fn key(dir: &Path) -> String {
        dir.to_string_lossy().into_owned()
    }

    /// Saves `sizes` of `dir` as a snapshot, unless the newest one is less
    /// than a day old. True when something changed (save the file).
    pub fn record(&mut self, dir: &Path, sizes: &HashMap<String, u64>, now: i64) -> bool {
        let key = Self::key(dir);
        let pos = self.folder.iter().position(|f| f.dir == key);
        if let Some(f) = pos.map(|i| &self.folder[i])
            && f.snapshots.last().is_some_and(|s| now - s.time < EVERY)
        {
            return false;
        }
        let mut biggest: Vec<(&String, &u64)> = sizes.iter().collect();
        biggest.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        let snapshot = Snapshot {
            time: now,
            sizes: biggest
                .into_iter()
                .take(MAX_CHILDREN)
                .map(|(k, v)| (k.clone(), *v))
                .collect(),
        };
        // The folder moves to the end: the most recently measured.
        let mut folder = match pos {
            Some(i) => self.folder.remove(i),
            None => FolderHistory {
                dir: key,
                snapshots: Vec::new(),
            },
        };
        folder.snapshots.push(snapshot);
        let extra = folder.snapshots.len().saturating_sub(KEEP);
        folder.snapshots.drain(..extra);
        self.folder.push(folder);
        let extra = self.folder.len().saturating_sub(MAX_FOLDERS);
        self.folder.drain(..extra);
        true
    }

    /// What to compare `dir` with now: the newest snapshot at least an hour
    /// old.
    pub fn baseline(&self, dir: &Path, now: i64) -> Option<&Snapshot> {
        let key = Self::key(dir);
        self.folder
            .iter()
            .find(|f| f.dir == key)?
            .snapshots
            .iter()
            .rev()
            .find(|s| now - s.time >= FRESH)
    }
}

/// How one child's size moved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub name: String,
    /// `None`: it is new.
    pub before: Option<u64>,
    /// `None`: it is gone.
    pub after: Option<u64>,
}

impl Change {
    pub fn delta(&self) -> i128 {
        i128::from(self.after.unwrap_or(0)) - i128::from(self.before.unwrap_or(0))
    }
}

/// The children whose size changed since `base`, the biggest change first.
pub fn changes(base: &Snapshot, now: &HashMap<String, u64>) -> Vec<Change> {
    let mut out: Vec<Change> = now
        .iter()
        .map(|(name, &size)| Change {
            name: name.clone(),
            before: base.sizes.get(name).copied(),
            after: Some(size),
        })
        .chain(
            base.sizes
                .iter()
                .filter(|(name, _)| !now.contains_key(*name))
                .map(|(name, &size)| Change {
                    name: name.clone(),
                    before: Some(size),
                    after: None,
                }),
        )
        .filter(|c| c.delta() != 0)
        .collect();
    out.sort_by(|a, b| {
        b.delta()
            .abs()
            .cmp(&a.delta().abs())
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sizes(pairs: &[(&str, u64)]) -> HashMap<String, u64> {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect()
    }

    #[test]
    fn records_daily_keeps_three_and_compares() {
        let dir = Path::new("/data");
        let mut h = SpaceHistory::default();
        let day = EVERY;
        assert!(h.record(dir, &sizes(&[("videos", 100), ("old", 5)]), 0));
        assert!(
            !h.record(dir, &sizes(&[("videos", 999)]), day / 2),
            "once a day"
        );
        assert!(h.baseline(dir, 10).is_none(), "too fresh to compare with");
        let base = h.baseline(dir, day).unwrap();
        let now = sizes(&[("videos", 160), ("new", 7)]);
        let c = changes(base, &now);
        assert_eq!(
            c.iter()
                .map(|c| (c.name.as_str(), c.delta()))
                .collect::<Vec<_>>(),
            [("videos", 60), ("new", 7), ("old", -5)]
        );
        for d in 1..=4 {
            assert!(h.record(dir, &now, d * day));
        }
        assert_eq!(h.folder[0].snapshots.len(), KEEP);
        assert_eq!(h.folder[0].snapshots[0].time, 2 * day);
        let back = SpaceHistory::from_toml(&h.to_toml()).unwrap();
        assert_eq!(back, h);
    }

    #[test]
    fn folders_are_bounded() {
        let mut h = SpaceHistory::default();
        for i in 0..MAX_FOLDERS + 5 {
            h.record(Path::new(&format!("/d{i}")), &sizes(&[("a", 1)]), 0);
        }
        assert_eq!(h.folder.len(), MAX_FOLDERS);
        assert_eq!(h.folder[0].dir, "/d5");
    }
}
