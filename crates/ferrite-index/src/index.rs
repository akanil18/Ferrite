//! The in-memory index: compact arrays with one entry per file or folder,
//! and the searches over them. Searching splits the names across threads
//! (rayon), each with its own matcher.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{MAIN_SEPARATOR, Path, PathBuf};

use nucleo::pattern::{CaseMatching, Normalization, Pattern};
use nucleo::{Config, Matcher, Utf32Str};
use rayon::prelude::*;

use crate::filter::Query;

/// One file or folder on its way into or out of the index.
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

    fn stat(&self) -> Stat {
        Stat {
            size: self.size,
            modified: self.modified,
            is_dir: self.is_dir,
        }
    }
}

/// What the index keeps about an entry besides its name.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Stat {
    pub size: u64,
    pub modified: i64,
    pub is_dir: bool,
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

/// Entries or names handled per task; big enough to amortize the matcher
/// setup.
const CHUNK: usize = 16 * 1024;
/// "No entry": the parent of a root.
pub(crate) const NONE: u32 = u32::MAX;
/// Marks folders in [`Index::name`].
const DIR: u32 = 1 << 31;
/// Sizes from here on are kept in [`Index::big`].
const BIG: u32 = u32::MAX;

/// File names, each distinct one stored once while names are being added in
/// bulk.
#[derive(Clone, Debug, Default)]
pub(crate) struct Names {
    pub text: String,
    /// Where each name ends in `text`.
    pub ends: Vec<u32>,
    /// Name hash to id; only kept while adding.
    seen: HashMap<u64, u32>,
}

impl Names {
    pub fn get(&self, id: u32) -> &str {
        let i = id as usize;
        let start = if i == 0 { 0 } else { self.ends[i - 1] };
        &self.text[start as usize..self.ends[i] as usize]
    }

    pub fn add(&mut self, name: &str) -> u32 {
        let mut hasher = DefaultHasher::new();
        name.hash(&mut hasher);
        let hash = hasher.finish();
        // On a hash collision the name is just stored again.
        if let Some(&id) = self.seen.get(&hash)
            && self.get(id) == name
        {
            return id;
        }
        let id = self.ends.len() as u32;
        self.text.push_str(name);
        self.ends.push(self.text.len() as u32);
        self.seen.insert(hash, id);
        id
    }
}

/// Every file and folder, as parallel arrays (18 bytes per entry plus the
/// distinct names). Entries know their parent, not their path; paths are
/// built when asked for. A parent always comes before its contents.
#[derive(Clone, Debug, Default)]
pub struct Index {
    pub(crate) parent: Vec<u32>,
    /// Name id, with [`DIR`] set for folders. Roots are named by full path.
    pub(crate) name: Vec<u32>,
    pub(crate) size: Vec<u32>,
    /// Unix seconds; 0 when unknown.
    pub(crate) modified: Vec<u32>,
    /// Bytes in the full path, for ranking.
    path_len: Vec<u16>,
    /// Sizes of 4 GB and more, by entry.
    pub(crate) big: HashMap<u32, u64>,
    pub(crate) names: Names,
    /// Folders by path; only kept while adding in bulk.
    known: HashMap<Box<str>, u32>,
}

fn trimmed(path: &str) -> &str {
    path.trim_end_matches(['/', '\\'])
}

fn same_name(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

impl Index {
    pub fn len(&self) -> usize {
        self.parent.len()
    }

    pub fn is_empty(&self) -> bool {
        self.parent.is_empty()
    }

    /// Files and their bytes.
    pub fn totals(&self) -> (u64, u64) {
        (0..self.len() as u32)
            .into_par_iter()
            .with_min_len(CHUNK)
            .filter(|&id| !self.is_dir(id))
            .map(|id| (1, self.size(id)))
            .reduce(|| (0, 0), |a, b| (a.0 + b.0, a.1 + b.1))
    }

    pub fn name(&self, id: u32) -> &str {
        self.names.get(self.name[id as usize] & !DIR)
    }

    pub fn is_dir(&self, id: u32) -> bool {
        self.name[id as usize] & DIR != 0
    }

    pub fn size(&self, id: u32) -> u64 {
        match self.size[id as usize] {
            BIG => self.big.get(&id).copied().unwrap_or(u64::from(BIG)),
            size => u64::from(size),
        }
    }

    pub fn modified(&self, id: u32) -> i64 {
        i64::from(self.modified[id as usize])
    }

    /// The full path of an entry.
    pub fn path(&self, id: u32) -> String {
        let mut chain = vec![id];
        let mut at = id;
        while self.parent[at as usize] != NONE {
            at = self.parent[at as usize];
            chain.push(at);
        }
        let mut path = String::with_capacity(usize::from(self.path_len[id as usize]) + 1);
        for &id in chain.iter().rev() {
            if !path.is_empty() && !path.ends_with(['/', '\\']) {
                let slash = path.contains('/') && !path.contains('\\');
                path.push(if slash { '/' } else { MAIN_SEPARATOR });
            }
            path.push_str(self.name(id));
        }
        path
    }

    pub fn get(&self, id: u32) -> Option<Record> {
        if id as usize >= self.len() {
            return None;
        }
        let path = self.path(id);
        let name_start = match self.parent[id as usize] {
            // A root's name is its last part.
            NONE => trimmed(&path).rfind(['/', '\\']).map_or(0, |i| i + 1),
            _ => path.len() - self.name(id).len(),
        };
        Some(Record {
            name_start: name_start as u32,
            path: path.into(),
            size: self.size(id),
            modified: self.modified(id),
            is_dir: self.is_dir(id),
        })
    }

    /// Adds records in bulk (a crawl). Folders should come before what is
    /// in them. Call [`Self::finish`] after the last batch.
    pub fn extend(&mut self, records: impl IntoIterator<Item = Record>) {
        let mut known = std::mem::take(&mut self.known);
        for r in records {
            let id = self.place(&mut known, &r);
            if r.is_dir {
                known.insert(trimmed(&r.path).into(), id);
            }
        }
        self.known = known;
    }

    /// Frees what only [`Self::extend`] needs.
    pub fn finish(&mut self) {
        self.known = HashMap::new();
        self.names.seen = HashMap::new();
        self.names.text.shrink_to_fit();
        self.names.ends.shrink_to_fit();
        self.parent.shrink_to_fit();
        self.name.shrink_to_fit();
        self.size.shrink_to_fit();
        self.modified.shrink_to_fit();
        self.path_len.shrink_to_fit();
    }

    /// Adds `r`, whose folder is looked up in `known` (missing folders are
    /// added too; one outside every root becomes a root).
    fn place(&mut self, known: &mut HashMap<Box<str>, u32>, r: &Record) -> u32 {
        let folder = r.parent();
        let parent = match known.get(folder) {
            Some(&id) => id,
            None => {
                let has_ancestor = Path::new(folder)
                    .ancestors()
                    .any(|a| known.contains_key(trimmed(&a.to_string_lossy())));
                if r.is_dir && !has_ancestor {
                    return self.push(NONE, &r.path, r.stat());
                }
                let dir = Record::new(Path::new(folder), 0, 0, true);
                let id = if has_ancestor {
                    self.place(known, &dir)
                } else {
                    self.push(NONE, folder, dir.stat())
                };
                known.insert(folder.into(), id);
                id
            }
        };
        self.push(parent, r.name(), r.stat())
    }

    /// Adds an entry inside `parent` (which has to be there already).
    fn push(&mut self, parent: u32, name: &str, stat: Stat) -> u32 {
        let name = self.names.add(name);
        self.push_named(parent, name, stat)
    }

    /// Like [`Self::push`], for a name already in [`Self::names`].
    pub(crate) fn push_named(&mut self, parent: u32, name: u32, stat: Stat) -> u32 {
        let id = self.len() as u32;
        let name_len = self.names.get(name).len().min(usize::from(u16::MAX));
        let above = match parent {
            NONE => 0,
            p => self.path_len[p as usize].saturating_add(1),
        };
        self.parent.push(parent);
        self.name.push(0);
        self.size.push(0);
        self.modified.push(0);
        self.path_len.push(above.saturating_add(name_len as u16));
        self.set(id, name, stat);
        id
    }

    fn set(&mut self, id: u32, name: u32, r: Stat) {
        let i = id as usize;
        self.name[i] = name | if r.is_dir { DIR } else { 0 };
        self.modified[i] = r.modified.clamp(0, i64::from(u32::MAX)) as u32;
        match u32::try_from(r.size) {
            Ok(size) if size != BIG => {
                self.size[i] = size;
                self.big.remove(&id);
            }
            _ => {
                self.size[i] = BIG;
                self.big.insert(id, r.size);
            }
        }
    }

    /// Rebuilds what is not stored in the saved file.
    pub(crate) fn fill_path_len(&mut self) {
        self.path_len = Vec::with_capacity(self.len());
        for i in 0..self.len() {
            let above = match self.parent[i] {
                NONE => 0,
                p => self.path_len[p as usize].saturating_add(1),
            };
            let len = self.name(i as u32).len().min(usize::from(u16::MAX)) as u16;
            self.path_len.push(above.saturating_add(len));
        }
    }

    /// The entries at `paths` and at every folder leading to them, by path.
    /// One parallel pass per level of depth, however many paths.
    fn resolve<'a>(&self, paths: impl Iterator<Item = &'a str>) -> HashMap<Box<str>, u32> {
        let mut found: HashMap<Box<str>, u32> = HashMap::new();
        let roots: Vec<(u32, &str)> = (0..self.len() as u32)
            .filter(|&i| self.parent[i as usize] == NONE)
            .map(|i| (i, trimmed(self.name(i))))
            .collect();
        // Folder to (path, bytes of it already matched).
        let mut wanted: HashMap<u32, Vec<(&str, usize)>> = HashMap::new();
        let unique: HashSet<&str> = paths.map(trimmed).collect();
        for path in unique {
            let root = roots
                .iter()
                .filter(|(_, r)| same_path(path, r) || is_under(path, r))
                .max_by_key(|(_, r)| r.len());
            if let Some(&(id, root)) = root {
                found.insert(path[..root.len()].into(), id);
                if path.len() > root.len() {
                    wanted.entry(id).or_default().push((path, root.len() + 1));
                }
            }
        }
        while !wanted.is_empty() {
            let mut is_wanted = vec![false; self.len()];
            for &id in wanted.keys() {
                is_wanted[id as usize] = true;
            }
            let matches: Vec<(u32, &str, usize)> = self
                .parent
                .par_iter()
                .enumerate()
                .with_min_len(CHUNK)
                .filter(|(_, p)| **p != NONE && is_wanted[**p as usize])
                .flat_map_iter(|(i, p)| {
                    let name = self.name(i as u32);
                    wanted[p].iter().filter_map(move |&(path, from)| {
                        let rest = &path[from..];
                        let len = rest.find(['/', '\\']).unwrap_or(rest.len());
                        same_name(&rest[..len], name).then_some((i as u32, path, from + len))
                    })
                })
                .collect();
            wanted.clear();
            for (id, path, end) in matches {
                found.insert(path[..end].into(), id);
                if end < path.len() {
                    wanted.entry(id).or_default().push((path, end + 1));
                }
            }
        }
        found
    }

    /// The entry at `path`.
    pub fn find(&self, path: &Path) -> Option<u32> {
        let path = path.to_string_lossy();
        let found = self.resolve(std::iter::once(&*path));
        found.get(trimmed(&path)).copied()
    }

    /// The entry at each of `paths`.
    pub fn find_all(&self, paths: &[&Path]) -> Vec<Option<u32>> {
        let paths: Vec<_> = paths.iter().map(|p| p.to_string_lossy()).collect();
        let found = self.resolve(paths.iter().map(|p| &**p));
        paths
            .iter()
            .map(|p| found.get(trimmed(p)).copied())
            .collect()
    }

    /// Removes each path in `gone` and everything under it, and replaces or
    /// adds `fresh` records. A few passes over the index, however many
    /// paths.
    pub fn update(&mut self, gone: &[PathBuf], fresh: Vec<Record>) {
        let gone: Vec<String> = gone
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let paths = gone.iter().map(String::as_str);
        let mut known = self.resolve(paths.chain(fresh.iter().map(|r| &*r.path)));
        let mut dead: Vec<u32> = gone
            .iter()
            .filter_map(|p| known.get(trimmed(p)).copied())
            .collect();
        // A file that became a folder, or the other way round.
        dead.extend(fresh.iter().filter_map(|r| {
            let id = *known.get(trimmed(&r.path))?;
            (self.is_dir(id) != r.is_dir).then_some(id)
        }));
        if !dead.is_empty() {
            let moved = self.remove(&dead);
            known.retain(|_, id| {
                *id = moved[*id as usize];
                *id != NONE
            });
        }
        for r in fresh {
            let key = trimmed(&r.path);
            if let Some(&id) = known.get(key) {
                let name = if self.parent[id as usize] == NONE {
                    self.name[id as usize] & !DIR
                } else {
                    self.names.add(r.name())
                };
                self.set(id, name, r.stat());
            } else {
                let id = self.place(&mut known, &r);
                known.insert(key.into(), id);
            }
        }
    }

    /// Removes entries and everything in them. Returns each old entry's new
    /// id ([`NONE`] when removed).
    fn remove(&mut self, gone: &[u32]) -> Vec<u32> {
        let mut moved = vec![0u32; self.len()];
        for &id in gone {
            moved[id as usize] = NONE;
        }
        let mut next = 0;
        for i in 0..self.len() {
            let parent = self.parent[i];
            // Parents come first, so theirs is already decided.
            if moved[i] == NONE || (parent != NONE && moved[parent as usize] == NONE) {
                moved[i] = NONE;
                continue;
            }
            moved[i] = next as u32;
            self.parent[next] = match parent {
                NONE => NONE,
                p => moved[p as usize],
            };
            self.name[next] = self.name[i];
            self.size[next] = self.size[i];
            self.modified[next] = self.modified[i];
            self.path_len[next] = self.path_len[i];
            next += 1;
        }
        self.parent.truncate(next);
        self.name.truncate(next);
        self.size.truncate(next);
        self.modified.truncate(next);
        self.path_len.truncate(next);
        self.big = std::mem::take(&mut self.big)
            .into_iter()
            .map(|(id, size)| (moved[id as usize], size))
            .filter(|(id, _)| *id != NONE)
            .collect();
        moved
    }

    /// What is directly in each of `folders`, by folder.
    pub fn children(&self, folders: &HashSet<u32>) -> HashMap<u32, Vec<u32>> {
        let pairs: Vec<(u32, u32)> = self
            .parent
            .par_iter()
            .enumerate()
            .with_min_len(CHUNK)
            .filter(|(_, p)| folders.contains(p))
            .map(|(i, p)| (*p, i as u32))
            .collect();
        let mut out: HashMap<u32, Vec<u32>> = HashMap::new();
        for (parent, id) in pairs {
            out.entry(parent).or_default().push(id);
        }
        out
    }

    /// For every entry, the direct child of `dir` it is in (or is), or
    /// [`NONE`] when it is not under `dir`. `None` when `dir` is unknown.
    pub(crate) fn branches(&self, dir: &Path) -> Option<Vec<u32>> {
        let dir = self.find(dir)?;
        let mut top: Vec<u32> = Vec::with_capacity(self.len());
        for (i, &parent) in self.parent.iter().enumerate() {
            top.push(match parent {
                NONE => NONE,
                p if p == dir => i as u32,
                p => top[p as usize],
            });
        }
        Some(top)
    }

    /// Whether the tagged paths of `query` (if it asks for tags) hold `id`.
    fn tagged(&self, query: &Query, id: u32) -> bool {
        query.tags.is_empty()
            || query
                .only
                .as_ref()
                .is_some_and(|only| only.contains(&self.path(id)))
    }

    /// Fuzzy-matches names against `query.text`, keeps records passing the
    /// filters, and returns the best `limit` hits. With filters but no text,
    /// newest first. Each distinct name is matched once. Returns `None` if
    /// `cancelled()` turned true meanwhile (checked between chunks).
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
        let scores = if query.text.is_empty() {
            None
        } else {
            Some(self.score_names(&query.text, cancelled))
        };
        let chunks: Vec<Vec<Hit>> = self
            .name
            .par_chunks(CHUNK)
            .enumerate()
            .map(|(chunk, names)| {
                if cancelled() {
                    return Vec::new();
                }
                let mut hits = Vec::new();
                for (i, name) in names.iter().enumerate() {
                    let id = (chunk * CHUNK + i) as u32;
                    let score = match &scores {
                        Some(scores) => match scores[(name & !DIR) as usize] {
                            0 => continue,
                            s => s - 1,
                        },
                        // Newest first: a score that grows with mtime.
                        None => self.modified[id as usize],
                    };
                    if query.has_filters()
                        && !query.accepts(
                            self.name(id),
                            self.is_dir(id),
                            self.size(id),
                            self.modified(id),
                            now,
                        )
                    {
                        continue;
                    }
                    if self.tagged(query, id) {
                        hits.push(Hit { id, score });
                    }
                }
                hits
            })
            .collect();
        if cancelled() {
            return None;
        }
        let mut hits: Vec<Hit> = chunks.into_iter().flatten().collect();
        let total = hits.len();
        let key = |h: &Hit| {
            let len = self.path_len[h.id as usize];
            (std::cmp::Reverse(h.score), len, h.id)
        };
        if hits.len() > limit && limit > 0 {
            hits.select_nth_unstable_by_key(limit - 1, key);
            hits.truncate(limit);
        }
        hits.sort_unstable_by_key(key);
        Some(SearchResult { hits, total })
    }

    /// Each name's match score plus one; 0 when it does not match.
    fn score_names(&self, text: &str, cancelled: &(dyn Fn() -> bool + Sync)) -> Vec<u32> {
        let pattern = Pattern::parse(text, CaseMatching::Smart, Normalization::Smart);
        let mut scores = vec![0u32; self.names.ends.len()];
        scores.par_chunks_mut(CHUNK).enumerate().for_each_init(
            || (Matcher::new(Config::DEFAULT), Vec::new()),
            |(matcher, buf), (chunk, out)| {
                if cancelled() {
                    return;
                }
                for (i, slot) in out.iter_mut().enumerate() {
                    let name = self.names.get((chunk * CHUNK + i) as u32);
                    *slot = pattern
                        .score(Utf32Str::new(name, buf), matcher)
                        .map_or(0, |s| s.saturating_add(1));
                }
            },
        );
        scores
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
        let Some(top) = self.branches(dir) else {
            return Vec::new();
        };
        let text = query.text.to_lowercase();
        let keep = |id: u32| {
            top[id as usize] != NONE
                && !self.is_dir(id)
                && (text.is_empty() || self.name(id).to_lowercase().contains(&text))
                && (!query.has_filters()
                    || query.accepts(self.name(id), false, self.size(id), self.modified(id), now))
                && self.tagged(query, id)
        };
        let top = (0..self.len() as u32)
            .into_par_iter()
            .fold(
                || TopN::new(limit),
                |mut top, id| {
                    if keep(id) {
                        top.push(self.size(id), id);
                    }
                    top
                },
            )
            .reduce(|| TopN::new(limit), TopN::merge);
        top.into_sorted().into_iter().map(|(_, id)| id).collect()
    }

    /// Files modified since `since` (unix seconds), newest first.
    pub fn recent_files(&self, since: i64, limit: usize) -> Vec<u32> {
        let mut ids: Vec<u32> = (0..self.len() as u32)
            .into_par_iter()
            .filter(|&i| !self.is_dir(i) && self.modified(i) >= since)
            .collect();
        ids.sort_unstable_by_key(|&i| std::cmp::Reverse(self.modified[i as usize]));
        ids.truncate(limit);
        ids
    }

    /// Bytes held in memory (capacity of the arrays and names).
    pub fn memory(&self) -> usize {
        let entries = [&self.parent, &self.name, &self.size, &self.modified]
            .iter()
            .map(|v| v.capacity() * 4)
            .sum::<usize>();
        entries
            + self.path_len.capacity() * 2
            + self.names.text.capacity()
            + self.names.ends.capacity() * 4
            + self.big.capacity() * 16
    }
}

fn same_path(a: &str, b: &str) -> bool {
    a.len() == b.len() && same_name(a, b)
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
            rec("/home/me", 0, 100, true),
            rec("/home/me/projects", 0, 100, true),
            rec("/home/me/projects/ferrite", 0, 100, true),
            rec("/home/me/projects/ferrite/Cargo.toml", 300, 500, false),
            rec("/home/me/projects/ferrite/src", 0, 100, true),
            rec("/home/me/projects/ferrite/src/main.rs", 2000, 900, false),
            rec("/home/me/docs", 0, 100, true),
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
        let indices = index.match_indices(&Query::parse("cgo"), 3);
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
        let paths = |index: &Index| -> Vec<String> {
            (0..index.len() as u32)
                .map(|i| index.path(i).replace('\\', "/"))
                .collect()
        };
        assert_eq!(
            paths(&index),
            [
                "/home/me",
                "/home/me/projects",
                "/home/me/docs",
                "/home/me/docs/report.pdf",
                "/home/me/docs/report-draft.pdf",
            ]
        );
        let report = index.find(Path::new("/home/me/docs/report.pdf")).unwrap();
        assert_eq!((index.size(report), index.modified(report)), (1, 1000));

        // Missing folders on the way are added; a file can become a folder.
        index.update(
            &[],
            vec![
                rec("/home/me/new/deep/a.txt", 5, 1, false),
                rec("/home/me/docs/report.pdf", 0, 1, true),
                rec("/home/me/docs/report.pdf/x", 7, 1, false),
            ],
        );
        let id = |p: &str| index.find(Path::new(p));
        assert!(index.is_dir(id("/home/me/new/deep").unwrap()));
        assert_eq!(index.size(id("/home/me/new/deep/a.txt").unwrap()), 5);
        assert_eq!(index.size(id("/home/me/docs/report.pdf/x").unwrap()), 7);
        assert!(id("/home/me/nope").is_none() && id("/elsewhere").is_none());
        assert_eq!(paths(&index).len(), 9);
    }

    #[test]
    fn huge_sizes_survive_removals() {
        let mut index = sample();
        let big = 7 << 32;
        index.update(&[], vec![rec("/home/me/docs/disk.vhdx", big, 1, false)]);
        index.update(&[PathBuf::from("/home/me/projects")], Vec::new());
        let disk = index.find(Path::new("/home/me/docs/disk.vhdx")).unwrap();
        assert_eq!(index.size(disk), big);
        let record = index.get(disk).unwrap();
        assert_eq!((record.name(), record.size), ("disk.vhdx", big));
        index.update(&[], vec![rec("/home/me/docs/disk.vhdx", 3, 1, false)]);
        assert_eq!(index.size(disk), 3);
    }

    #[test]
    fn recent_files_newest_first() {
        let index = sample();
        let ids = index.recent_files(400, 10);
        let names: Vec<&str> = ids.iter().map(|&i| index.name(i)).collect();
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
        index.finish();
        println!("{} entries, {} KB", index.len(), index.memory() / 1024);
        let start = std::time::Instant::now();
        let found = index.find(Path::new("/home/me/beta/lib9/none")).is_some();
        println!("path lookup in {:?} ({found})", start.elapsed());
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
        index.extend([rec("/home/me", 0, 0, true)]);
        index.extend((0..1_000_000u32).map(|i| {
            let path = format!("/home/me/d{}/f{i}.bin", i % 1000);
            let size = u64::from(i.wrapping_mul(2_654_435_761));
            Record::new(Path::new(&path), size, 0, false)
        }));
        index.finish();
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
