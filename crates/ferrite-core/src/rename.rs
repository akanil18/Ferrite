//! Bulk rename: validate edited names and plan the moves.
//!
//! Renames that collide with each other (a→b, b→a) are done in two phases
//! via temporary names, so swaps and rotations work.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::Path;

use crate::ops::Op;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RenameError {
    /// The buffer must keep one line per selected item.
    LineCount {
        expected: usize,
        got: usize,
    },
    /// Line numbers are 1-based.
    Empty {
        line: usize,
    },
    Invalid {
        line: usize,
        reason: String,
    },
    /// Two lines ask for the same name.
    Duplicate {
        name: String,
        lines: (usize, usize),
    },
    /// The new name is taken by another item in the folder.
    Collision {
        line: usize,
        name: String,
    },
}

impl RenameError {
    /// The (1-based) line to highlight, if any.
    pub fn line(&self) -> Option<usize> {
        match self {
            RenameError::LineCount { .. } => None,
            RenameError::Empty { line }
            | RenameError::Invalid { line, .. }
            | RenameError::Collision { line, .. } => Some(*line),
            RenameError::Duplicate { lines, .. } => Some(lines.1),
        }
    }
}

impl fmt::Display for RenameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RenameError::LineCount { expected, got } => {
                write!(
                    f,
                    "Expected {expected} lines, found {got}. Keep one name per line."
                )
            }
            RenameError::Empty { line } => write!(f, "Line {line} is empty."),
            RenameError::Invalid { line, reason } => write!(f, "Line {line}: {reason}."),
            RenameError::Duplicate { name, lines } => {
                write!(f, "Lines {} and {} are both \"{name}\".", lines.0, lines.1)
            }
            RenameError::Collision { line, name } => {
                write!(f, "Line {line}: \"{name}\" already exists in this folder.")
            }
        }
    }
}

/// Case-insensitive file systems (Windows, macOS) treat `A` and `a` as one name.
fn key(name: &str) -> String {
    if cfg!(any(windows, target_os = "macos")) {
        name.to_lowercase()
    } else {
        name.to_owned()
    }
}

/// Why `name` cannot be a file name, if it can't.
pub fn invalid_reason(name: &str) -> Option<String> {
    if name == "." || name == ".." {
        return Some(format!("\"{name}\" is not allowed"));
    }
    if name.contains('/') || (cfg!(windows) && name.contains('\\')) {
        return Some("names can't contain a path separator".into());
    }
    if name.contains('\0') {
        return Some("names can't contain NUL".into());
    }
    if cfg!(windows) {
        if let Some(c) = name
            .chars()
            .find(|c| "<>:\"|?*".contains(*c) || (*c as u32) < 32)
        {
            return Some(format!(
                "Windows doesn't allow '{}' in names",
                c.escape_default()
            ));
        }
        if name.ends_with(['.', ' ']) {
            return Some("Windows doesn't allow names ending in a dot or space".into());
        }
        let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
        const RESERVED: [&str; 22] = [
            "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
            "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
        ];
        if RESERVED.contains(&stem.as_str()) {
            return Some(format!("\"{stem}\" is a reserved name on Windows"));
        }
    }
    None
}

/// Validates the edited buffer against the original names and returns the
/// `(old, new)` pairs that actually change.
///
/// `existing` is every name in the folder (including the ones being renamed).
pub fn validate(
    old: &[String],
    buffer: &str,
    existing: &[String],
) -> Result<Vec<(String, String)>, RenameError> {
    let mut lines: Vec<&str> = buffer.lines().collect();
    // A single trailing empty line (from a final newline) is fine.
    if lines.len() == old.len() + 1 && lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    if lines.len() != old.len() {
        return Err(RenameError::LineCount {
            expected: old.len(),
            got: lines.len(),
        });
    }

    let mut seen: HashMap<String, usize> = HashMap::new();
    for (i, raw) in lines.iter().enumerate() {
        let line = i + 1;
        let name = raw.trim_end_matches('\r');
        if name.trim().is_empty() {
            return Err(RenameError::Empty { line });
        }
        if let Some(reason) = invalid_reason(name) {
            return Err(RenameError::Invalid { line, reason });
        }
        if let Some(first) = seen.insert(key(name), line) {
            return Err(RenameError::Duplicate {
                name: name.to_owned(),
                lines: (first, line),
            });
        }
    }

    // Names that will be free: everything except the ones being renamed away.
    let leaving: HashSet<String> = old.iter().map(|n| key(n)).collect();
    let staying: HashSet<String> = existing
        .iter()
        .map(|n| key(n))
        .filter(|k| !leaving.contains(k))
        .collect();
    for (i, raw) in lines.iter().enumerate() {
        let name = raw.trim_end_matches('\r');
        if staying.contains(&key(name)) {
            return Err(RenameError::Collision {
                line: i + 1,
                name: name.to_owned(),
            });
        }
    }

    Ok(old
        .iter()
        .zip(&lines)
        .map(|(o, n)| (o.clone(), n.trim_end_matches('\r').to_owned()))
        .filter(|(o, n)| o != n)
        .collect())
}

/// Moves that perform `renames` inside `dir`. Renames whose target is
/// another item's current name go through a temporary name first.
pub fn plan(dir: &Path, renames: &[(String, String)]) -> Vec<Op> {
    let sources: HashSet<String> = renames.iter().map(|(o, _)| key(o)).collect();
    let needs_temp = |new: &str, old: &str| sources.contains(&key(new)) && key(new) != key(old);
    let mut ops = Vec::new();
    let mut second = Vec::new();
    for (i, (old, new)) in renames.iter().enumerate() {
        if needs_temp(new, old) {
            let temp = dir.join(format!(".ferrite-rename-{}-{i}", std::process::id()));
            ops.push(Op::Move {
                from: dir.join(old),
                to: temp.clone(),
            });
            second.push(Op::Move {
                from: temp,
                to: dir.join(new),
            });
        } else {
            ops.push(Op::Move {
                from: dir.join(old),
                to: dir.join(new),
            });
        }
    }
    ops.extend(second);
    ops
}

/// Runs a bulk-rename command (`s/find/replace/g`, `num Photo {n:03}`,
/// `lower`, `upper`, `title`) over `lines`. `Ok(None)` means `cmd` is not
/// one of these.
pub fn transform(lines: &[String], cmd: &str) -> Result<Option<Vec<String>>, String> {
    let cmd = cmd.trim();
    let (word, rest) = cmd.split_once(' ').unwrap_or((cmd, ""));
    let out = match word {
        "lower" => lines.iter().map(|l| l.to_lowercase()).collect(),
        "upper" => lines.iter().map(|l| l.to_uppercase()).collect(),
        "title" => lines
            .iter()
            .map(|l| {
                let (stem, ext) = split_ext(l);
                title_case(stem) + ext
            })
            .collect(),
        "num" => number(lines, rest.trim())?,
        _ if cmd.starts_with('s')
            && cmd.len() > 1
            && !cmd[1..].starts_with(char::is_alphanumeric) =>
        {
            substitute(lines, &cmd[1..])?
        }
        _ => return Ok(None),
    };
    Ok(Some(out))
}

/// Splits `name` into stem and extension (with its dot). Dotfiles like
/// `.bashrc` have no extension.
pub fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    }
}

fn title_case(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut start = true;
    for c in text.chars() {
        if start {
            out.extend(c.to_uppercase());
        } else {
            out.extend(c.to_lowercase());
        }
        start = c.is_whitespace() || matches!(c, '-' | '_' | '.' | '(' | '[');
    }
    out
}

/// `num Photo {n:03}` (or `{n}`, `{n:03:10}` to start at 10): each line
/// becomes the template with its number, keeping the extension.
fn number(lines: &[String], template: &str) -> Result<Vec<String>, String> {
    let open = template
        .find("{n")
        .ok_or("num needs {n} in the template, like :num Photo {n:03}")?;
    let close = open
        + template[open..]
            .find('}')
            .ok_or("num: {n without a closing }")?;
    let spec = &template[open + 2..close];
    let mut parts = spec.trim_start_matches(':').split(':');
    let width = parts.next().unwrap_or("");
    let first = parts.next().unwrap_or("1");
    let (pad, width) = match width {
        "" => (false, 0),
        w => (
            w.starts_with('0'),
            w.parse::<usize>()
                .map_err(|_| format!("num: bad width `{w}`"))?,
        ),
    };
    let first: usize = first
        .parse()
        .map_err(|_| format!("num: bad start `{first}`"))?;
    let (before, after) = (&template[..open], &template[close + 1..]);
    Ok(lines
        .iter()
        .enumerate()
        .map(|(i, line)| {
            let n = first + i;
            let n = if pad {
                format!("{n:0width$}")
            } else {
                format!("{n:width$}")
            };
            format!("{before}{n}{after}{}", split_ext(line).1)
        })
        .collect())
}

/// `/find/replace/flags` (any delimiter): regex find, `$1` or `\1` for
/// groups, `g` for every match, `i` to ignore case.
fn substitute(lines: &[String], body: &str) -> Result<Vec<String>, String> {
    let mut chars = body.chars();
    let delim = chars.next().ok_or("s needs /find/replace/")?;
    let mut fields = vec![String::new()];
    let mut escaped = false;
    for c in chars {
        if escaped {
            if c != delim {
                fields.last_mut().unwrap().push('\\');
            }
            fields.last_mut().unwrap().push(c);
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == delim && fields.len() < 3 {
            fields.push(String::new());
        } else {
            fields.last_mut().unwrap().push(c);
        }
    }
    if escaped {
        fields.last_mut().unwrap().push('\\');
    }
    if fields.len() < 2 {
        return Err(format!("s needs {delim}find{delim}replace{delim}"));
    }
    let find = &fields[0];
    let replace = backrefs(&fields[1]);
    let flags = fields.get(2).map_or("", String::as_str);
    if let Some(bad) = flags.chars().find(|c| !matches!(c, 'g' | 'i')) {
        return Err(format!("s: unknown flag `{bad}`"));
    }
    let re = regex::RegexBuilder::new(find)
        .case_insensitive(flags.contains('i'))
        .build()
        .map_err(|e| {
            format!(
                "s: {}",
                e.to_string().lines().last().unwrap_or("bad pattern")
            )
        })?;
    let limit = if flags.contains('g') { 0 } else { 1 };
    Ok(lines
        .iter()
        .map(|l| re.replacen(l, limit, replace.as_str()).into_owned())
        .collect())
}

/// Vim's `\1` and `&`, and `$1`, become the regex crate's `${1}` and
/// `${0}` (so `$1_x` is group 1, not a group named `1_x`).
fn backrefs(replace: &str) -> String {
    let mut out = String::with_capacity(replace.len());
    let mut chars = replace.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some(d) if d.is_ascii_digit() => out.push_str(&format!("${{{d}}}")),
                Some('&') => out.push('&'),
                Some('$') => out.push_str("$$"),
                Some(other) => out.push(other),
                None => out.push('\\'),
            },
            '&' => out.push_str("${0}"),
            '$' if chars.peek().is_some_and(char::is_ascii_digit) => {
                let mut n = String::new();
                while let Some(d) = chars.next_if(char::is_ascii_digit) {
                    n.push(d);
                }
                out.push_str(&format!("${{{n}}}"));
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| (*s).to_owned()).collect()
    }

    fn run(names: &[&str], cmd: &str) -> Vec<String> {
        transform(&lines(names), cmd).unwrap().unwrap()
    }

    #[test]
    fn substitute_with_regex_groups_and_flags() {
        let names = ["IMG_001.jpg", "img_002.JPG", "notes.txt"];
        assert_eq!(
            run(&names, "s/img_/photo-/"),
            ["IMG_001.jpg", "photo-002.JPG", "notes.txt"]
        );
        assert_eq!(run(&names, "s/img_/photo-/i")[0], "photo-001.jpg");
        assert_eq!(run(&["a-a-a"], "s/a/b/"), ["b-a-a"]);
        assert_eq!(run(&["a-a-a"], "s/a/b/g"), ["b-b-b"]);
        assert_eq!(
            run(&["2024-05 report"], r"s/(\d+)-(\d+)/\2.\1/"),
            ["05.2024 report"]
        );
        assert_eq!(run(&["2024-05"], "s/(\\d+)-(\\d+)/$2_$1/"), ["05_2024"]);
        assert_eq!(run(&["a/b"], r"s#/#\\#"), [r"a\b"]);
        assert_eq!(run(&["x.txt"], r"s/\.txt$/.md/"), ["x.md"]);
        assert_eq!(run(&["ab"], "s/b/[&]/"), ["a[b]"]);
        assert_eq!(run(&["ab"], r"s/b/\&/"), ["a&"]);
        assert_eq!(run(&["日本語.txt"], "s/本/-/"), ["日-語.txt"]);
        assert!(transform(&lines(&["a"]), "s/(/x/").is_err());
        assert!(transform(&lines(&["a"]), "s/a/b/z").is_err());
        assert!(transform(&lines(&["a"]), "s").unwrap().is_none());
        assert!(transform(&lines(&["a"]), "set").unwrap().is_none());
    }

    #[test]
    fn numbering_keeps_extensions() {
        let names = ["a.jpg", "b.tar.gz", ".bashrc", "noext"];
        assert_eq!(
            run(&names, "num Photo {n:03}"),
            ["Photo 001.jpg", "Photo 002.gz", "Photo 003", "Photo 004"]
        );
        assert_eq!(
            run(&["a.png", "b.png"], "num {n}-x"),
            ["1-x.png", "2-x.png"]
        );
        assert_eq!(run(&["a", "b"], "num {n:02:9}"), ["09", "10"]);
        assert!(transform(&lines(&["a"]), "num Photo").is_err());
        assert!(transform(&lines(&["a"]), "num {n:zz}").is_err());
    }

    #[test]
    fn case_commands() {
        let names = ["Hello World.TXT", "élan vital.md", ".hidden"];
        assert_eq!(
            run(&names, "lower"),
            ["hello world.txt", "élan vital.md", ".hidden"]
        );
        assert_eq!(
            run(&names, "upper"),
            ["HELLO WORLD.TXT", "ÉLAN VITAL.MD", ".HIDDEN"]
        );
        assert_eq!(
            run(
                &["my-file_name here.TXT", "élan vital.md", ".bashrc"],
                "title"
            ),
            ["My-File_Name Here.TXT", "Élan Vital.md", ".Bashrc"]
        );
        assert_eq!(split_ext("archive.tar.gz"), ("archive.tar", ".gz"));
        assert_eq!(split_ext(".bashrc"), (".bashrc", ""));
        assert_eq!(split_ext("x."), ("x", "."));
    }
    use std::fs;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn unchanged_lines_are_skipped() {
        let old = s(&["a.txt", "b.txt"]);
        let r = validate(&old, "a.txt\nc.txt\n", &old).unwrap();
        assert_eq!(r, [("b.txt".to_owned(), "c.txt".to_owned())]);
    }

    #[test]
    fn line_count_must_match() {
        let old = s(&["a", "b"]);
        assert_eq!(
            validate(&old, "a", &old),
            Err(RenameError::LineCount {
                expected: 2,
                got: 1
            })
        );
        assert_eq!(
            validate(&old, "a\nb\nc", &old),
            Err(RenameError::LineCount {
                expected: 2,
                got: 3
            })
        );
    }

    #[test]
    fn empty_and_invalid_names_are_rejected() {
        let old = s(&["a", "b"]);
        assert_eq!(
            validate(&old, "a\n  ", &old),
            Err(RenameError::Empty { line: 2 })
        );
        assert!(matches!(
            validate(&old, "x/y\nb", &old),
            Err(RenameError::Invalid { line: 1, .. })
        ));
        assert!(matches!(
            validate(&old, "..\nb", &old),
            Err(RenameError::Invalid { line: 1, .. })
        ));
        if cfg!(windows) {
            assert!(matches!(
                validate(&old, "a\nwhat?", &old),
                Err(RenameError::Invalid { line: 2, .. })
            ));
            assert!(matches!(
                validate(&old, "con.txt\nb", &old),
                Err(RenameError::Invalid { .. })
            ));
            assert!(matches!(
                validate(&old, "a.\nb", &old),
                Err(RenameError::Invalid { .. })
            ));
        }
    }

    #[test]
    fn duplicates_are_rejected() {
        let old = s(&["a", "b", "c"]);
        assert_eq!(
            validate(&old, "x\ny\nx", &old),
            Err(RenameError::Duplicate {
                name: "x".into(),
                lines: (1, 3)
            })
        );
    }

    #[test]
    fn collisions_with_other_files_are_rejected() {
        let old = s(&["a"]);
        let existing = s(&["a", "taken"]);
        assert_eq!(
            validate(&old, "taken", &existing),
            Err(RenameError::Collision {
                line: 1,
                name: "taken".into()
            })
        );
        // Taking a name that is itself being renamed away is fine.
        let old = s(&["a", "b"]);
        assert!(validate(&old, "b\na", &old).is_ok());
    }

    #[test]
    fn crlf_and_trailing_newline_are_tolerated() {
        let old = s(&["a", "b"]);
        let r = validate(&old, "x\r\ny\r\n", &old).unwrap();
        assert_eq!(r[1], ("b".into(), "y".into()));
    }

    #[test]
    fn errors_point_at_lines() {
        assert_eq!(RenameError::Empty { line: 3 }.line(), Some(3));
        assert_eq!(
            RenameError::LineCount {
                expected: 1,
                got: 2
            }
            .line(),
            None
        );
        assert!(
            RenameError::Collision {
                line: 1,
                name: "x".into()
            }
            .to_string()
            .contains("already exists")
        );
    }

    #[test]
    fn swap_uses_temporary_names_and_applies() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("a"), "A").unwrap();
        fs::write(tmp.path().join("b"), "B").unwrap();
        let old = s(&["a", "b"]);
        let renames = validate(&old, "b\na", &old).unwrap();
        let ops = plan(tmp.path(), &renames);
        assert_eq!(ops.len(), 4);
        let trash = crate::ops::FolderTrash {
            dir: tmp.path().join(".trash"),
        };
        crate::ops::execute(&ops, &trash).unwrap();
        assert_eq!(fs::read_to_string(tmp.path().join("a")).unwrap(), "B");
        assert_eq!(fs::read_to_string(tmp.path().join("b")).unwrap(), "A");
        // And the whole batch undoes as one.
        let undo: Vec<Op> = ops.iter().rev().map(Op::inverse).collect();
        crate::ops::execute(&undo, &trash).unwrap();
        assert_eq!(fs::read_to_string(tmp.path().join("a")).unwrap(), "A");
    }

    #[test]
    fn simple_renames_need_no_temp() {
        let ops = plan(Path::new("d"), &[("a".into(), "x".into())]);
        assert_eq!(
            ops,
            [Op::Move {
                from: Path::new("d").join("a"),
                to: Path::new("d").join("x")
            }]
        );
    }
}
