//! Type-to-filter for one folder: every word of the query must appear in
//! the name, ignoring case. Plain substrings keep the result predictable
//! (folder order is kept, nothing is re-ranked) and fast on 100,000 names.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NameFilter {
    query: String,
    /// Lowercase words of the query.
    words: Vec<Vec<char>>,
}

impl NameFilter {
    /// None for a query with no words (which would match everything).
    pub fn new(query: &str) -> Option<Self> {
        let words: Vec<Vec<char>> = query
            .split_whitespace()
            .map(|w| w.chars().map(lower).collect())
            .collect();
        (!words.is_empty()).then(|| Self {
            query: query.to_owned(),
            words,
        })
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    /// True if everything this filter matches is among what `earlier`
    /// matched, so the earlier result can be narrowed instead of starting
    /// over (typing more letters).
    pub fn narrows(&self, earlier: &NameFilter) -> bool {
        self.query.starts_with(&earlier.query)
    }

    pub fn matches(&self, name: &str) -> bool {
        if name.is_ascii() {
            // The common case, without allocating.
            let name = name.as_bytes();
            return self.words.iter().all(|w| ascii_contains(name, w));
        }
        let name: Vec<char> = name.chars().map(lower).collect();
        self.words.iter().all(|w| find(&name, w).is_some())
    }

    /// Character indices of the first match of each word, sorted, for
    /// highlighting.
    pub fn positions(&self, name: &str) -> Vec<u32> {
        let name: Vec<char> = name.chars().map(lower).collect();
        let mut out: Vec<u32> = self
            .words
            .iter()
            .filter_map(|w| find(&name, w).map(|at| (at, w.len())))
            .flat_map(|(at, len)| (at..at + len).map(|i| i as u32))
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }
}

/// One lowercase char per char, so indices line up with the name's.
fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// `word` (lowercase) in the ASCII `name`, ignoring case: only positions
/// whose first letter matches are compared further.
fn ascii_contains(name: &[u8], word: &[char]) -> bool {
    let Some((&first, rest)) = word.split_first() else {
        return true;
    };
    if !word.iter().all(char::is_ascii) || name.len() < word.len() {
        return false;
    }
    let first = first as u8;
    (0..=name.len() - word.len()).any(|i| {
        name[i].to_ascii_lowercase() == first
            && name[i + 1..]
                .iter()
                .zip(rest)
                .all(|(&b, &c)| b.to_ascii_lowercase() == c as u8)
    })
}

fn find(name: &[char], word: &[char]) -> Option<usize> {
    if word.len() > name.len() {
        return None;
    }
    name.windows(word.len()).position(|win| win == word)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_word_must_appear_ignoring_case() {
        let f = NameFilter::new("rep 2026").unwrap();
        assert!(f.matches("Report-2026.pdf"));
        assert!(f.matches("2026 REPORT"));
        assert!(!f.matches("report-2025.pdf"));
        assert!(!f.matches("re"));
        assert!(NameFilter::new("   ").is_none());
    }

    #[test]
    fn handles_names_beyond_ascii() {
        let f = NameFilter::new("zoë").unwrap();
        assert!(f.matches("Fotos von ZOË.jpg"));
        assert_eq!(f.positions("Fotos von ZOË.jpg"), [10, 11, 12]);
        assert!(!NameFilter::new("é").unwrap().matches("cafe"));
    }

    #[test]
    fn positions_cover_each_word_once() {
        let f = NameFilter::new("ab b").unwrap();
        assert_eq!(f.positions("xxAbBy"), [2, 3]);
        assert_eq!(NameFilter::new("e").unwrap().positions("eee"), [0]);
    }

    #[test]
    fn typing_more_narrows() {
        let ab = NameFilter::new("ab").unwrap();
        assert!(NameFilter::new("abc").unwrap().narrows(&ab));
        assert!(NameFilter::new("ab c").unwrap().narrows(&ab));
        assert!(!NameFilter::new("a").unwrap().narrows(&ab));
    }

    #[test]
    #[ignore = "timing; run with --release -- --ignored"]
    fn filters_100k_names_within_a_frame() {
        let names: Vec<String> = (0..100_000)
            .map(|i| format!("file_{i:06}_report.txt"))
            .collect();
        let f = NameFilter::new("05 rep").unwrap();
        let start = std::time::Instant::now();
        let n = names.iter().filter(|n| f.matches(n)).count();
        let took = start.elapsed();
        println!("{n} matches in {took:?}");
        assert!(took.as_millis() < 16);
    }
}
