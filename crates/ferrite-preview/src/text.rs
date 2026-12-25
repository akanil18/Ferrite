//! Plain-text previews: read the head of a file off-thread, cancellably.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use ferrite_core::jobs::CancelToken;

use crate::Preview;

/// How much of a file the text preview reads and keeps.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_bytes: usize,
    pub max_lines: usize,
    pub max_line_chars: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_bytes: 256 * 1024,
            max_lines: 5_000,
            max_line_chars: 1_000,
        }
    }
}

impl Limits {
    /// The defaults with the size set in `config.toml`.
    pub fn configured() -> Self {
        Self {
            max_bytes: crate::limits::text_bytes(),
            ..Self::default()
        }
    }
}

const READ_CHUNK: usize = 16 * 1024;
const BINARY_SNIFF: usize = 8 * 1024;
const TAB: &str = "    ";

/// Loads a text preview. Returns `None` if `cancel` was set while loading.
pub fn load_text(path: &Path, cancel: &CancelToken, limits: Limits) -> Option<Preview> {
    let bytes = match read_head(path, cancel, limits.max_bytes) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return None,
        Err(err) => return Some(Preview::Failed(err.to_string())),
    };
    let (bytes, truncated) = bytes;
    Some(from_bytes(&bytes, truncated, limits))
}

/// A text preview of bytes already read; `truncated` says the source had
/// more.
pub fn from_bytes(bytes: &[u8], truncated: bool, limits: Limits) -> Preview {
    if bytes.is_empty() {
        return Preview::Empty;
    }
    if bytes[..bytes.len().min(BINARY_SNIFF)].contains(&0) {
        return Preview::Binary;
    }
    let (lines, cut) = split_lines(&decode(bytes, truncated), limits);
    Preview::Text {
        lines,
        truncated: truncated || cut,
    }
}

/// Reads up to `max` bytes. `Ok(None)` means cancelled; the flag says whether
/// the file had more data.
fn read_head(
    path: &Path,
    cancel: &CancelToken,
    max: usize,
) -> std::io::Result<Option<(Vec<u8>, bool)>> {
    let mut file = File::open(path)?;
    let mut buf = Vec::new();
    let mut chunk = vec![0; READ_CHUNK];
    loop {
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let n = file.read(&mut chunk)?;
        if n == 0 {
            return Ok(Some((buf, false)));
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > max {
            buf.truncate(max);
            return Ok(Some((buf, true)));
        }
    }
}

/// Decodes UTF-8 leniently. When the read stopped mid-file, a character cut
/// in half at the end is dropped rather than shown as a replacement char.
fn decode(bytes: &[u8], truncated: bool) -> String {
    // A UTF-8 byte order mark (common on Windows) is not content.
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let end = match std::str::from_utf8(bytes) {
        Err(e) if truncated && e.error_len().is_none() => e.valid_up_to(),
        _ => bytes.len(),
    };
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

/// Splits into display lines; returns whether anything was cut.
fn split_lines(text: &str, limits: Limits) -> (Vec<String>, bool) {
    let mut cut = false;
    let mut lines = Vec::new();
    for line in text.lines() {
        if lines.len() == limits.max_lines {
            cut = true;
            break;
        }
        let mut shown = String::new();
        for (i, c) in line.chars().enumerate() {
            if i == limits.max_line_chars {
                shown.push('…');
                break;
            }
            match c {
                '\t' => shown.push_str(TAB),
                c => shown.push(c),
            }
        }
        lines.push(shown);
    }
    (lines, cut)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn load(bytes: &[u8], limits: Limits) -> Preview {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("f");
        fs::write(&path, bytes).unwrap();
        load_text(&path, &CancelToken::new(), limits).unwrap()
    }

    fn lines(p: &Preview) -> (&[String], bool) {
        match p {
            Preview::Text { lines, truncated } => (lines, *truncated),
            other => panic!("expected text, got {other:?}"),
        }
    }

    #[test]
    fn reads_lines_and_expands_tabs() {
        let p = load(b"fn main() {\r\n\tprintln!();\n}\n", Limits::default());
        let (l, truncated) = lines(&p);
        assert_eq!(l, ["fn main() {", "    println!();", "}"]);
        assert!(!truncated);
    }

    #[test]
    fn empty_and_binary_files() {
        assert_eq!(load(b"", Limits::default()), Preview::Empty);
        assert_eq!(
            load(b"\x89PNG\r\n\x1a\n\0\0\0", Limits::default()),
            Preview::Binary
        );
    }

    #[test]
    fn large_files_are_truncated_by_bytes() {
        let limits = Limits {
            max_bytes: 10,
            ..Limits::default()
        };
        let p = load(b"0123456789abcdef", limits);
        assert_eq!(lines(&p), (&["0123456789".to_owned()][..], true));
    }

    #[test]
    fn line_count_and_length_are_capped() {
        let limits = Limits {
            max_lines: 2,
            max_line_chars: 3,
            ..Limits::default()
        };
        let p = load(b"abcdef\nxy\nthird\n", limits);
        assert_eq!(lines(&p), (&["abc…".to_owned(), "xy".to_owned()][..], true));
    }

    #[test]
    fn utf8_cut_at_the_limit_is_dropped_cleanly() {
        // "é" is two bytes; a 2-byte limit splits it after "a".
        let limits = Limits {
            max_bytes: 2,
            ..Limits::default()
        };
        let p = load("aé".as_bytes(), limits);
        assert_eq!(lines(&p).0, ["a"]);
    }

    #[test]
    fn invalid_utf8_is_shown_lossily() {
        let p = load(b"ok \xff here", Limits::default());
        assert_eq!(lines(&p).0, ["ok \u{FFFD} here"]);
    }

    #[test]
    fn missing_file_fails_and_cancel_returns_none() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("missing");
        let p = load_text(&missing, &CancelToken::new(), Limits::default());
        assert!(matches!(p, Some(Preview::Failed(_))));

        let path = tmp.path().join("f");
        fs::write(&path, "hello").unwrap();
        let cancel = CancelToken::new();
        cancel.cancel();
        assert_eq!(load_text(&path, &cancel, Limits::default()), None);
    }
}
