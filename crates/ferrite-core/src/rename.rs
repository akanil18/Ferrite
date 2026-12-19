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

#[cfg(test)]
mod tests {
    use super::*;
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
