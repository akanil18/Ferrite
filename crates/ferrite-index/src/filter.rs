//! Search query parsing: free text plus filter chips.
//!
//! `report ext:pdf,docx size:>1mb modified:<7d` is the text `report` with
//! three filters. Tokens that look like filters but don't parse stay text,
//! so typing never errors.

/// Splits a `content:` filter off `input`: `content:word` runs to the next
/// space, `content:"two words"` to the closing quote (or the end).
fn take_content(input: &str) -> (Option<String>, String) {
    let lower = input.to_ascii_lowercase();
    let at_start = |i: usize| i == 0 || input[..i].ends_with(char::is_whitespace);
    let Some(start) = lower
        .match_indices("content:")
        .map(|(i, _)| i)
        .find(|&i| at_start(i))
    else {
        return (None, input.to_owned());
    };
    let value_at = start + "content:".len();
    let value = &input[value_at..];
    let (text, end) = if let Some(quoted) = value.strip_prefix('"') {
        match quoted.find('"') {
            Some(close) => (&quoted[..close], value_at + close + 2),
            None => (quoted, input.len()),
        }
    } else {
        let len = value.find(char::is_whitespace).unwrap_or(value.len());
        (&value[..len], value_at + len)
    };
    let rest = format!("{} {}", &input[..start], &input[end..]);
    let text = (!text.is_empty()).then(|| text.to_owned());
    (text, rest)
}

/// Seconds in the units `modified:` accepts.
const MINUTE: i64 = 60;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;
const WEEK: i64 = 7 * DAY;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    /// Fuzzy text (filters removed), trimmed.
    pub text: String,
    /// Lowercase extensions without the dot; empty means any.
    pub ext: Vec<String>,
    /// Size bounds in bytes, inclusive/exclusive as typed.
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
    /// Modified within this many seconds of now (`modified:<7d`).
    pub newer_than: Option<i64>,
    /// Modified longer ago than this many seconds (`modified:>30d`).
    pub older_than: Option<i64>,
    /// Folders only (`type:dir`) or files only (`type:file`).
    pub dirs: Option<bool>,
    /// Tag names (`tag:review`); the UI resolves them into `only`.
    pub tags: Vec<String>,
    /// Full paths a result must be one of (the tagged ones).
    pub only: Option<std::sync::Arc<std::collections::HashSet<String>>>,
    /// Text to find inside files (`content:word` or `content:"two words"`):
    /// searched under the current folder rather than in the index.
    pub content: Option<String>,
}

impl Query {
    pub fn parse(input: &str) -> Self {
        let mut q = Query::default();
        let (content, rest) = take_content(input);
        q.content = content;
        let mut text = Vec::new();
        for token in rest.split_whitespace() {
            if !q.apply_filter(token) {
                text.push(token);
            }
        }
        q.text = text.join(" ");
        q
    }

    /// True when there is nothing to search for.
    pub fn is_empty(&self) -> bool {
        self.text.is_empty() && !self.has_filters() && self.content.is_none()
    }

    pub fn has_filters(&self) -> bool {
        !self.ext.is_empty()
            || self.min_size.is_some()
            || self.max_size.is_some()
            || self.newer_than.is_some()
            || self.older_than.is_some()
            || self.dirs.is_some()
            || !self.tags.is_empty()
    }

    /// Applies one `key:value` token; false if it isn't a valid filter.
    fn apply_filter(&mut self, token: &str) -> bool {
        let Some((key, value)) = token.split_once(':') else {
            return false;
        };
        match key.to_ascii_lowercase().as_str() {
            "ext" => {
                let exts: Vec<String> = value
                    .split(',')
                    .map(|e| e.trim_start_matches('.').to_lowercase())
                    .filter(|e| !e.is_empty())
                    .collect();
                if exts.is_empty() {
                    return false;
                }
                self.ext.extend(exts);
                true
            }
            "size" => match compare(value).and_then(|(op, v)| Some((op, parse_size(v)?))) {
                Some(('>', n)) => {
                    self.min_size = Some(n);
                    true
                }
                Some(('<', n)) => {
                    self.max_size = Some(n);
                    true
                }
                _ => false,
            },
            "modified" | "mod" => {
                match compare(value).and_then(|(op, v)| Some((op, parse_age(v)?))) {
                    Some(('<', secs)) => {
                        self.newer_than = Some(secs);
                        true
                    }
                    Some(('>', secs)) => {
                        self.older_than = Some(secs);
                        true
                    }
                    _ => false,
                }
            }
            "tag" if !value.is_empty() => {
                self.tags.push(value.to_lowercase());
                true
            }
            "type" | "is" => match value.to_ascii_lowercase().as_str() {
                "dir" | "folder" => {
                    self.dirs = Some(true);
                    true
                }
                "file" => {
                    self.dirs = Some(false);
                    true
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// Chip labels for the active filters, in a stable order.
    pub fn chips(&self) -> Vec<String> {
        let mut chips = Vec::new();
        if let Some(text) = &self.content {
            chips.push(format!("contains \u{201c}{text}\u{201d}"));
        }
        if !self.ext.is_empty() {
            chips.push(format!("ext:{}", self.ext.join(",")));
        }
        if let Some(n) = self.min_size {
            chips.push(format!("size > {}", ferrite_core::format::format_size(n)));
        }
        if let Some(n) = self.max_size {
            chips.push(format!("size < {}", ferrite_core::format::format_size(n)));
        }
        if let Some(s) = self.newer_than {
            chips.push(format!("modified < {}", format_age(s)));
        }
        if let Some(s) = self.older_than {
            chips.push(format!("modified > {}", format_age(s)));
        }
        for tag in &self.tags {
            chips.push(format!("tag:{tag}"));
        }
        match self.dirs {
            Some(true) => chips.push("folders".to_owned()),
            Some(false) => chips.push("files".to_owned()),
            None => {}
        }
        chips
    }

    /// Whether a record passes the filters (not the text).
    pub fn accepts(&self, name: &str, is_dir: bool, size: u64, modified: i64, now: i64) -> bool {
        if self.dirs.is_some_and(|d| d != is_dir) {
            return false;
        }
        if !self.ext.is_empty() {
            if is_dir {
                return false;
            }
            let Some((_, ext)) = name.rsplit_once('.') else {
                return false;
            };
            if !self.ext.iter().any(|e| e.eq_ignore_ascii_case(ext)) {
                return false;
            }
        }
        // Size filters only make sense for files.
        if (self.min_size.is_some() || self.max_size.is_some()) && is_dir {
            return false;
        }
        if self.min_size.is_some_and(|min| size <= min)
            || self.max_size.is_some_and(|max| size >= max)
        {
            return false;
        }
        let age = now - modified;
        if self.newer_than.is_some_and(|s| modified == 0 || age > s) {
            return false;
        }
        if self.older_than.is_some_and(|s| modified == 0 || age < s) {
            return false;
        }
        true
    }
}

/// `">1mb"` -> `('>', "1mb")`. `>=` and `<=` are accepted as `>` and `<`.
fn compare(value: &str) -> Option<(char, &str)> {
    let op = value.chars().next()?;
    if op != '>' && op != '<' {
        return None;
    }
    let rest = value[1..].trim_start_matches('=');
    (!rest.is_empty()).then_some((op, rest))
}

/// `"1.5mb"` -> bytes (1024-based). A bare number is bytes.
pub fn parse_size(text: &str) -> Option<u64> {
    let text = text.to_ascii_lowercase();
    let split = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let number: f64 = number.parse().ok()?;
    let scale: u64 = match unit {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1 << 10,
        "m" | "mb" | "mib" => 1 << 20,
        "g" | "gb" | "gib" => 1 << 30,
        "t" | "tb" | "tib" => 1 << 40,
        _ => return None,
    };
    (number >= 0.0).then_some((number * scale as f64) as u64)
}

/// `"7d"` -> seconds. Units: m(inutes), h, d, w; a bare number is days.
pub fn parse_age(text: &str) -> Option<i64> {
    let text = text.to_ascii_lowercase();
    let split = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let n: i64 = number.parse().ok()?;
    let scale = match unit {
        "m" | "min" => MINUTE,
        "h" => HOUR,
        "" | "d" => DAY,
        "w" => WEEK,
        _ => return None,
    };
    n.checked_mul(scale)
}

fn format_age(secs: i64) -> String {
    match secs {
        s if s % WEEK == 0 => format!("{}w", s / WEEK),
        s if s % DAY == 0 => format!("{}d", s / DAY),
        s if s % HOUR == 0 => format!("{}h", s / HOUR),
        s => format!("{}m", s / MINUTE),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn content_filters_take_a_word_or_a_quoted_phrase() {
        let q = Query::parse("ext:rs content:todo main");
        assert_eq!(q.content.as_deref(), Some("todo"));
        assert_eq!(q.text, "main");
        assert_eq!(q.ext, ["rs"]);
        let q = Query::parse("content:\"fn main\" size:>1kb");
        assert_eq!(q.content.as_deref(), Some("fn main"));
        assert!(q.min_size.is_some() && q.text.is_empty());
        assert_eq!(
            Query::parse("content:\"open end").content.as_deref(),
            Some("open end")
        );
        assert!(Query::parse("content:").content.is_none());
        assert!(Query::parse("mycontent:x").content.is_none());
        assert!(!Query::parse("content:x").is_empty());
        assert_eq!(
            Query::parse("content:x").chips()[0],
            "contains \u{201c}x\u{201d}"
        );
    }

    use super::*;
    use proptest::prelude::*;

    proptest! {
        /// Any input parses; filters come out and the rest stays as text.
        #[test]
        fn any_query_parses(input in "\\PC{0,60}") {
            let _ = Query::parse(&input);
        }

        #[test]
        fn filters_are_taken_out_of_the_text(
            word in "[a-z]{1,8}",
            ext in "[a-z0-9]{1,5}",
            kb in 1u64..100_000,
            days in 1i64..400,
        ) {
            let q = Query::parse(&format!("{word} ext:{ext} size:>{kb}kb modified:<{days}d"));
            prop_assert_eq!(q.text, word);
            prop_assert_eq!(q.ext, vec![ext]);
            prop_assert!(q.min_size.is_some_and(|s| s.abs_diff(kb * 1024) <= 1024));
            prop_assert_eq!(q.newer_than, Some(days * 86_400));
        }

        #[test]
        fn sizes_scale_by_unit(n in 0u64..1_000_000) {
            prop_assert_eq!(parse_size(&n.to_string()), Some(n));
            prop_assert_eq!(parse_size(&format!("{n}kb")), Some(n << 10));
            prop_assert_eq!(parse_size(&format!("{n}MB")), Some(n << 20));
        }
    }

    #[test]
    fn splits_text_and_filters() {
        let q = Query::parse("annual report ext:pdf,.DOCX size:>1mb modified:<7d");
        assert_eq!(q.text, "annual report");
        assert_eq!(q.ext, ["pdf", "docx"]);
        assert_eq!(q.min_size, Some(1 << 20));
        assert_eq!(q.newer_than, Some(7 * DAY));
        assert_eq!(
            q.chips(),
            ["ext:pdf,docx", "size > 1.0 MB", "modified < 1w"]
        );
    }

    #[test]
    fn sizes_and_ages() {
        assert_eq!(parse_size("10"), Some(10));
        assert_eq!(parse_size("1.5kb"), Some(1536));
        assert_eq!(parse_size("2G"), Some(2 << 30));
        assert_eq!(parse_size("mb"), None);
        assert_eq!(parse_size("3parsecs"), None);
        assert_eq!(parse_age("30m"), Some(30 * MINUTE));
        assert_eq!(parse_age("12h"), Some(12 * HOUR));
        assert_eq!(parse_age("2w"), Some(2 * WEEK));
        assert_eq!(parse_age("5"), Some(5 * DAY));
        assert_eq!(parse_age("d"), None);
    }

    #[test]
    fn bad_filters_stay_text() {
        let q = Query::parse("size:huge ext: modified:<soon http://x");
        assert_eq!(q.text, "size:huge ext: modified:<soon http://x");
        assert!(!q.has_filters());
        assert!(Query::parse("   ").is_empty());
        let q = Query::parse("size:<=10kb type:dir modified:>1d");
        assert_eq!(q.max_size, Some(10 * 1024));
        assert_eq!(q.dirs, Some(true));
        assert_eq!(q.older_than, Some(DAY));
        assert!(q.text.is_empty());
    }

    #[test]
    fn accepts_records() {
        let now = 1_000_000;
        let q = Query::parse("ext:pdf size:>1kb modified:<1d");
        assert!(q.accepts("a.PDF", false, 4096, now - 60, now));
        assert!(!q.accepts("a.pdf", false, 100, now - 60, now));
        assert!(!q.accepts("a.pdf", false, 4096, now - 2 * DAY, now));
        assert!(!q.accepts("a.txt", false, 4096, now - 60, now));
        assert!(!q.accepts("pdf", false, 4096, now - 60, now));
        assert!(!q.accepts("x.pdf", true, 4096, now - 60, now));
        assert!(Query::parse("type:dir").accepts("src", true, 0, 0, now));
        assert!(!Query::parse("modified:<1d").accepts("x", false, 0, 0, now));
    }

    #[test]
    fn tag_filters() {
        let q = Query::parse("plan tag:Review tag:done tag:");
        assert_eq!(q.tags, ["review", "done"]);
        assert_eq!(q.text, "plan tag:");
        assert!(q.has_filters());
        assert!(q.chips().contains(&"tag:review".to_owned()));
        assert!(!Query::parse("tag:x").is_empty());
    }
}
