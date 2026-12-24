//! The in-memory index: one compact record per file or folder, and the
//! searches over it. Searching splits the records across threads (rayon),
//! each with its own matcher.

use std::path::{Path, PathBuf};

use nucleo::pattern::{CaseMatching, Normalization, Pattern};
use nucleo::{Config, Matcher, Utf32Str};
use rayon::prelude::*;

use crate::filter::Query;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    /// Full path, `/`- or `\`-separated as the OS gives it.
    pub path: Box<str>,
    /// Byte offset of the file name in `path`.
    name_start: u32,
    pub size: u64,
    /// Unix seconds; 0 when unknown.
    pub modified: i64,
    pub is_dir: bool,
}

impl Record {
    pub fn new(path: &Path, size: u64, modified: i64, is_dir: bool) -> Self {
        let text = path.to_string_lossy();
        let name_len = path.file_name().map_or(0, |n| n.to_string_lossy().len());
        let name_start = text.len().saturating_sub(name_len) as u32;
        Self {
            path: text.into(),
            name_start,
            size,
            modified,
            is_dir,
        }
    }

    pub fn name(&self) -> &str {
        &self.path[self.name_start as usize..]
    }

    /// The folder containing this record.
    pub fn parent(&self) -> &str {
        self.path[..self.name_start as usize].trim_end_matches(['/', '\\'])
    }

    pub fn path_buf(&self) -> PathBuf {
        PathBuf::from(&*self.path)
    }
}

/// A search hit: a record and its match score (higher is better).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hit {
    pub id: u32,
    pub score: u32,
}

#[derive(Debug, Default)]
pub struct SearchResult {
    /// Best hits first, at most `limit`.
    pub hits: Vec<Hit>,
    /// Every match, not just the ones returned.
    pub total: usize,
}

/// Records searched per task; big enough to amortize the matcher setup.
const CHUNK: usize = 16 * 1024;

#[derive(Debug, Default)]
pub struct Index {
    records: Vec<Record>,
}

impl Index {
    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn get(&self, id: u32) -> Option<&Record> {
        self.records.get(id as usize)
    }

    pub fn records(&self) -> &[Record] {
        &self.records
    }

    pub fn extend(&mut self, records: impl IntoIterator<Item = Record>) {
        self.records.extend(records);
    }

    pub fn clear(&mut self) {
        self.records.clear();
    }

    /// Removes each path in `gone` and everything under it, and replaces or
    /// adds `fresh` records. One pass over the index, however many paths.
    pub fn update(&mut self, gone: &[PathBuf], fresh: Vec<Record>) {
        let replaced: std::collections::HashSet<&str> = fresh.iter().map(|r| &*r.path).collect();
        let gone: Vec<String> = gone
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let under = |path: &str| {
            gone.iter().any(|g| {
                path.strip_prefix(g.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '\\']))
            })
        };
        self.records
            .retain(|r| !replaced.contains(&*r.path) && !under(&r.path));
        let mut seen = std::collections::HashSet::new();
        let fresh: Vec<Record> = fresh
            .into_iter()
            .rev()
            .filter(|r| seen.insert(r.path.clone()))
            .collect();
        self.records.extend(fresh.into_iter().rev());
    }

    /// Fuzzy-matches names against `query.text`, keeps records passing the
    /// filters, and returns the best `limit` hits. With filters but no text,
    /// newest first. Returns `None` if `cancelled()` turned true meanwhile
    /// (checked between chunks).
    pub fn search(
        &self,
        query: &Query,
        now: i64,
        limit: usize,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Option<SearchResult> {
        if query.is_empty() {
            return Some(SearchResult::default());
        }
        let pattern = Pattern::parse(&query.text, CaseMatching::Smart, Normalization::Smart);
        let has_text = !query.text.is_empty();
        let chunks: Vec<Vec<Hit>> = self
            .records
            .par_chunks(CHUNK)
            .enumerate()
            .map_init(
                || (Matcher::new(Config::DEFAULT), Vec::new()),
                |(matcher, buf), (chunk_index, chunk)| {
                    if cancelled() {
                        return Vec::new();
                    }
                    let base = chunk_index * CHUNK;
                    let mut hits = Vec::new();
                    for (i, r) in chunk.iter().enumerate() {
                        let score = if has_text {
                            match pattern.score(Utf32Str::new(r.name(), buf), matcher) {
                                Some(s) => s,
                                None => continue,
                            }
                        } else {
                            // Newest first: a score that grows with mtime.
                            r.modified.clamp(0, u32::MAX as i64) as u32
                        };
                        if query.has_filters()
                            && !query.accepts(r.name(), r.is_dir, r.size, r.modified, now)
                        {
                            continue;
                        }
                        if !query.tags.is_empty()
                            && !query.only.as_ref().is_some_and(|o| o.contains(&*r.path))
                        {
                            continue;
                        }
                        hits.push(Hit {
                            id: (base + i) as u32,
                            score,
                        });
                    }
                    hits
                },
            )
            .collect();
        if cancelled() {
            return None;
        }
        let mut hits: Vec<Hit> = chunks.into_iter().flatten().collect();
        let total = hits.len();
        let key = |h: &Hit| {
            let r = &self.records[h.id as usize];
            (std::cmp::Reverse(h.score), r.path.len(), h.id)
        };
        if hits.len() > limit && limit > 0 {
            hits.select_nth_unstable_by_key(limit - 1, key);
            hits.truncate(limit);
        }
        hits.sort_unstable_by_key(key);
        Some(SearchResult { hits, total })
    }

    /// Character indices of `query.text` in the name of `id`, for
    /// highlighting.
    pub fn match_indices(&self, query: &Query, id: u32) -> Vec<u32> {
        let Some(r) = self.get(id) else {
            return Vec::new();
        };
        let pattern = Pattern::parse(&query.text, CaseMatching::Smart, Normalization::Smart);
        let mut matcher = Matcher::new(Config::DEFAULT);
        let mut buf = Vec::new();
        let mut indices = Vec::new();
        pattern.indices(
            Utf32Str::new(r.name(), &mut buf),
            &mut matcher,
            &mut indices,
        );
        indices.sort_unstable();
        indices.dedup();
        indices
    }

    /// The `limit` biggest files under `dir` (at any depth) that pass
    /// `query`'s filters and contain its text in their name, biggest first.
    /// Each thread keeps a bounded heap, so this is one parallel pass.
    pub fn largest(&self, dir: &Path, query: &Query, now: i64, limit: usize) -> Vec<u32> {
        let dir = dir.to_string_lossy();
        let text = query.text.to_lowercase();
        let keep = |r: &Record| {
            !r.is_dir
                && is_under(&r.path, &dir)
                && (text.is_empty() || r.name().to_lowercase().contains(&text))
                && (!query.has_filters()
                    || query.accepts(r.name(), r.is_dir, r.size, r.modified, now))
                && (query.tags.is_empty()
                    || query.only.as_ref().is_some_and(|o| o.contains(&*r.path)))
        };
        let top = self
            .records
            .par_iter()
            .enumerate()
            .fold(
                || TopN::new(limit),
                |mut top, (i, r)| {
                    if keep(r) {
                        top.push(r.size, i as u32);
                    }
                    top
                },
            )
            .reduce(|| TopN::new(limit), TopN::merge);
        top.into_sorted().into_iter().map(|(_, id)| id).collect()
    }

    /// Files modified since `since` (unix seconds), newest first.
    pub fn recent_files(&self, since: i64, limit: usize) -> Vec<u32> {
        let mut ids: Vec<u32> = self
            .records
            .par_iter()
            .enumerate()
            .filter(|(_, r)| !r.is_dir && r.modified >= since)
            .map(|(i, _)| i as u32)
            .collect();
        ids.sort_unstable_by_key(|&i| std::cmp::Reverse(self.records[i as usize].modified));
        ids.truncate(limit);
        ids
    }
}

/// True when `path` is inside `dir` (not `dir` itself). Letter case is
/// ignored on Windows.
pub fn is_under(path: &str, dir: &str) -> bool {
    let dir = dir.trim_end_matches(['/', '\\']);
    if path.len() <= dir.len() || !path.is_char_boundary(dir.len()) {
        return false;
    }
    let (head, rest) = path.split_at(dir.len());
    let same = if cfg!(windows) {
        head.eq_ignore_ascii_case(dir)
    } else {
        head == dir
    };
    same && rest.starts_with(['/', '\\'])
}

/// The `limit` biggest `(size, item)` pairs pushed: a min-heap that drops
/// the smallest once full.
pub struct TopN<T: Ord> {
    limit: usize,
    heap: std::collections::BinaryHeap<std::cmp::Reverse<(u64, T)>>,
}

impl<T: Ord> TopN<T> {
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            heap: std::collections::BinaryHeap::new(),
        }
    }

    pub fn push(&mut self, size: u64, item: T) {
        if self.limit == 0 {
            return;
        }
        if self.heap.len() < self.limit {
            self.heap.push(std::cmp::Reverse((size, item)));
        } else if self.heap.peek().is_some_and(|min| size > min.0.0) {
            self.heap.pop();
            self.heap.push(std::cmp::Reverse((size, item)));
        }
    }

    pub fn merge(mut self, other: Self) -> Self {
        for std::cmp::Reverse((size, item)) in other.heap {
            self.push(size, item);
        }
        self
    }

    /// Biggest first.
    pub fn into_sorted(self) -> Vec<(u64, T)> {
        let mut out: Vec<_> = self.heap.into_iter().map(|r| r.0).collect();
        out.sort_unstable_by(|a, b| b.cmp(a));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(path: &str, size: u64, modified: i64, is_dir: bool) -> Record {
        Record::new(Path::new(path), size, modified, is_dir)
    }

    fn sample() -> Index {
        let mut index = Index::default();
        index.extend([
            rec("/home/me/projects", 0, 100, true),
            rec("/home/me/projects/ferrite", 0, 100, true),
            rec("/home/me/projects/ferrite/Cargo.toml", 300, 500, false),
            rec("/home/me/projects/ferrite/src/main.rs", 2000, 900, false),
            rec("/home/me/docs/report.pdf", 3 << 20, 800, false),
            rec("/home/me/docs/report-draft.pdf", 1000, 50, false),
        ]);
        index
    }

    #[test]
    fn largest_files_under_a_folder() {
        let index = sample();
        let names = |dir: &str, q: &str, limit| {
            index
                .largest(Path::new(dir), &Query::parse(q), 1000, limit)
                .into_iter()
                .map(|i| index.get(i).unwrap().name().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names("/home/me", "", 10),
            ["report.pdf", "main.rs", "report-draft.pdf", "Cargo.toml"]
        );
        assert_eq!(names("/home/me", "", 2), ["report.pdf", "main.rs"]);
        assert_eq!(
            names("/home/me/projects/", "", 10),
            ["main.rs", "Cargo.toml"]
        );
        assert_eq!(
            names("/home/me", "ext:pdf", 10),
            ["report.pdf", "report-draft.pdf"]
        );
        assert_eq!(names("/home/me", "draft", 10), ["report-draft.pdf"]);
        assert_eq!(
            names("/home/me", "size:>1kb", 10),
            ["report.pdf", "main.rs"]
        );
        assert!(names("/home/me/docs/report.pdf", "", 10).is_empty());
        assert!(
            names("/home/m", "", 10).is_empty(),
            "not a prefix of a name"
        );
    }

    #[test]
    fn top_n_keeps_the_biggest() {
        let mut a = TopN::new(3);
        for (s, i) in [(5, 'a'), (1, 'b'), (9, 'c'), (7, 'd')] {
            a.push(s, i);
        }
        let mut b = TopN::new(3);
        b.push(8, 'e');
        assert_eq!(a.merge(b).into_sorted(), [(9, 'c'), (8, 'e'), (7, 'd')]);
        let mut none = TopN::new(0);
        none.push(1, 'x');
        assert!(none.into_sorted().is_empty());
    }

    fn names(index: &Index, result: &SearchResult) -> Vec<String> {
        result
            .hits
            .iter()
            .map(|h| index.get(h.id).unwrap().name().to_owned())
            .collect()
    }

    #[test]
    fn record_names_and_parents() {
        let r = rec("/home/me/a.txt", 1, 2, false);
        assert_eq!(r.name(), "a.txt");
        assert_eq!(r.parent(), "/home/me");
    }

    #[test]
    fn fuzzy_search_with_filters() {
        let index = sample();
        let no = || false;
        let r = index
            .search(&Query::parse("report"), 1000, 10, &no)
            .unwrap();
        assert_eq!(r.total, 2);
        assert_eq!(names(&index, &r)[0], "report.pdf"); // shorter path wins a tie
        let r = index
            .search(&Query::parse("rep size:>1mb"), 1000, 10, &no)
            .unwrap();
        assert_eq!(names(&index, &r), ["report.pdf"]);
        let r = index
            .search(&Query::parse("ext:pdf"), 1000, 10, &no)
            .unwrap();
        assert_eq!(names(&index, &r), ["report.pdf", "report-draft.pdf"]);
        let r = index
            .search(&Query::parse("ferrite"), 1000, 1, &no)
            .unwrap();
        assert_eq!(r.total, 1);
        assert!(
            index
                .search(&Query::parse(""), 1000, 10, &no)
                .unwrap()
                .hits
                .is_empty()
        );
        let indices = index.match_indices(&Query::parse("cgo"), 2);
        assert_eq!(indices, [0, 3, 4]);
    }

    #[test]
    fn cancelled_search_returns_none() {
        let index = sample();
        assert!(index.search(&Query::parse("a"), 0, 10, &|| true).is_none());
    }

    #[test]
    fn update_removes_subtrees_and_replaces() {
        let mut index = sample();
        index.update(
            &[PathBuf::from("/home/me/projects/ferrite")],
            vec![rec("/home/me/docs/report.pdf", 1, 1000, false)],
        );
        let paths: Vec<&str> = index.records().iter().map(|r| &*r.path).collect();
        assert_eq!(
            paths,
            [
                "/home/me/projects",
                "/home/me/docs/report-draft.pdf",
                "/home/me/docs/report.pdf"
            ]
        );
        assert_eq!(index.records()[2].modified, 1000);
    }

    #[test]
    fn recent_files_newest_first() {
        let index = sample();
        let ids = index.recent_files(400, 10);
        let names: Vec<&str> = ids.iter().map(|&i| index.get(i).unwrap().name()).collect();
        assert_eq!(names, ["main.rs", "report.pdf", "Cargo.toml"]);
    }

    /// 1M synthetic records; prints per-query latency.
    /// `cargo test -p ferrite-index --release -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn search_one_million() {
        let words = [
            "alpha", "beta", "gamma", "delta", "report", "invoice", "photo", "notes", "main", "lib",
        ];
        let exts = ["rs", "pdf", "jpg", "md", "txt", "toml"];
        let mut index = Index::default();
        index.extend((0..1_000_000u32).map(|i| {
            let w = words[(i % 10) as usize];
            let v = words[(i / 10 % 10) as usize];
            let e = exts[(i % 6) as usize];
            let path = format!("/home/me/{v}/{w}{}/{w}_{v}_{i}.{e}", i % 100);
            Record::new(Path::new(&path), u64::from(i), i64::from(i), false)
        }));
        let no = || false;
        for q in [
            "r",
            "re",
            "rep",
            "repo",
            "report",
            "rpt inv",
            "photo ext:jpg size:>500kb",
            "zzzz",
        ] {
            let query = Query::parse(q);
            let start = std::time::Instant::now();
            let r = index.search(&query, 2_000_000, 200, &no).unwrap();
            println!("{q:>28}: {:>7} matches in {:?}", r.total, start.elapsed());
        }
    }

    /// `cargo test -p ferrite-index --release -- --ignored largest --nocapture`
    #[test]
    #[ignore]
    fn largest_one_million() {
        let mut index = Index::default();
        index.extend((0..1_000_000u32).map(|i| {
            let path = format!("/home/me/d{}/f{i}.bin", i % 1000);
            let size = u64::from(i.wrapping_mul(2_654_435_761));
            Record::new(Path::new(&path), size, 0, false)
        }));
        let query = Query::parse("");
        for _ in 0..3 {
            let start = std::time::Instant::now();
            let top = index.largest(Path::new("/home/me"), &query, 0, 1000);
            let took = start.elapsed();
            println!("top {} of 1M in {took:?}", top.len());
            assert_eq!(top.len(), 1000);
        }
    }
}
