//! Frecency: folders ranked by how often and how recently they were visited.
//! Persisted as a small TOML file in the config dir.

use std::collections::BTreeMap;

use nucleo::pattern::{CaseMatching, Normalization, Pattern};
use nucleo::{Config, Matcher, Utf32Str};
use serde::{Deserialize, Serialize};

const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;
const WEEK: i64 = 7 * DAY;

/// Folders kept; the least useful are dropped beyond this.
const MAX_ENTRIES: usize = 2000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Visit {
    pub count: u32,
    /// Unix seconds.
    pub last: i64,
}

impl Visit {
    /// Visits weighted by recency (zoxide-style buckets).
    pub fn score(&self, now: i64) -> f64 {
        let age = now - self.last;
        let weight = if age < HOUR {
            4.0
        } else if age < DAY {
            2.0
        } else if age < WEEK {
            1.0
        } else {
            0.25
        };
        f64::from(self.count) * weight
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Frecency {
    #[serde(default)]
    pub folders: BTreeMap<String, Visit>,
}

/// A ranked folder.
#[derive(Clone, Debug, PartialEq)]
pub struct Ranked {
    pub path: String,
    pub score: f64,
    pub visits: u32,
    /// Matched character indices in `path`.
    pub matched: Vec<u32>,
}

impl Frecency {
    pub fn from_toml(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| e.to_string())
    }

    pub fn to_toml(&self) -> String {
        toml::to_string(self).unwrap_or_default()
    }

    pub fn visit(&mut self, path: &str, now: i64) {
        let v = self.folders.entry(path.to_owned()).or_default();
        v.count = v.count.saturating_add(1);
        v.last = now;
        if self.folders.len() > MAX_ENTRIES {
            self.prune(now);
        }
    }

    pub fn forget(&mut self, path: &str) {
        self.folders.remove(path);
    }

    /// Drops the lowest-scoring tenth.
    fn prune(&mut self, now: i64) {
        let mut scores: Vec<(f64, String)> = self
            .folders
            .iter()
            .map(|(p, v)| (v.score(now), p.clone()))
            .collect();
        scores.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (_, p) in scores.into_iter().take(MAX_ENTRIES / 10) {
            self.folders.remove(&p);
        }
    }

    /// Folders matching `query` (fuzzy, on the whole path), best first:
    /// by frecency, then by match quality.
    pub fn rank(&self, query: &str, now: i64, limit: usize) -> Vec<Ranked> {
        let pattern = Pattern::parse(query, CaseMatching::Smart, Normalization::Smart);
        let mut matcher = Matcher::new(Config::DEFAULT.match_paths());
        let mut buf = Vec::new();
        let mut out: Vec<(Ranked, u32)> = Vec::new();
        for (path, visit) in &self.folders {
            let haystack = Utf32Str::new(path, &mut buf);
            let mut matched = Vec::new();
            let Some(fit) = (if query.is_empty() {
                Some(0)
            } else {
                pattern.indices(haystack, &mut matcher, &mut matched)
            }) else {
                continue;
            };
            matched.sort_unstable();
            matched.dedup();
            out.push((
                Ranked {
                    path: path.clone(),
                    score: visit.score(now),
                    visits: visit.count,
                    matched,
                },
                fit,
            ));
        }
        out.sort_by(|(a, fa), (b, fb)| {
            b.score
                .total_cmp(&a.score)
                .then(fb.cmp(fa))
                .then(a.path.cmp(&b.path))
        });
        out.into_iter().take(limit).map(|(r, _)| r).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_by_visits_and_recency() {
        let now = 10 * WEEK;
        let mut f = Frecency::default();
        for _ in 0..10 {
            f.visit("/old/projects/archive", now - 3 * WEEK);
        }
        for _ in 0..3 {
            f.visit("/home/projects/ferrite", now - 60);
        }
        f.visit("/home/projects/voice-lab", now - 2 * DAY);
        let ranked = f.rank("proj", now, 10);
        let paths: Vec<&str> = ranked.iter().map(|r| r.path.as_str()).collect();
        // 3 recent visits (x4) beat 10 old ones (x0.25).
        assert_eq!(
            paths,
            [
                "/home/projects/ferrite",
                "/old/projects/archive",
                "/home/projects/voice-lab"
            ]
        );
        assert_eq!(ranked[0].visits, 3);
        assert!(!ranked[0].matched.is_empty());
        assert!(f.rank("zzz", now, 10).is_empty());
        assert_eq!(f.rank("", now, 2).len(), 2);
    }

    #[test]
    fn round_trips_through_toml() {
        let mut f = Frecency::default();
        f.visit("C:\\Users\\me\\Documents", 1234);
        f.visit("/home/me/a b", 99);
        let back = Frecency::from_toml(&f.to_toml()).unwrap();
        assert_eq!(back, f);
        assert_eq!(Frecency::from_toml("").unwrap(), Frecency::default());
        assert!(Frecency::from_toml("folders = 3").is_err());
    }

    #[test]
    fn prunes_beyond_the_cap() {
        let mut f = Frecency::default();
        for i in 0..=MAX_ENTRIES {
            f.visit(&format!("/d/{i}"), i as i64);
        }
        assert!(f.folders.len() <= MAX_ENTRIES);
        assert!(f.folders.contains_key(&format!("/d/{MAX_ENTRIES}")));
    }
}
