//! A line by line comparison of two texts.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line<'a> {
    Same(&'a str),
    Removed(&'a str),
    Added(&'a str),
    /// This many equal lines are left out.
    Skipped(usize),
}

/// Beyond this many line pairs, differing parts are shown as one block.
const MAX_PAIRS: usize = 4_000_000;

/// What changed from `old` to `new`, with `context` equal lines around each
/// change. Empty if the texts are equal.
pub fn diff<'a>(old: &'a [String], new: &'a [String], context: usize) -> Vec<Line<'a>> {
    let start = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let (a, b) = (&old[start..], &new[start..]);
    let end = a.iter().rev().zip(b.iter().rev());
    let end = end.take_while(|(a, b)| a == b).count();
    let (a, b) = (&a[..a.len() - end], &b[..b.len() - end]);
    if a.is_empty() && b.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<Line> = old[..start].iter().map(|l| Line::Same(l)).collect();
    middle(a, b, &mut lines);
    lines.extend(old[old.len() - end..].iter().map(|l| Line::Same(l)));
    fold(&lines, context)
}

/// Compares by the longest common subsequence.
fn middle<'a>(a: &'a [String], b: &'a [String], out: &mut Vec<Line<'a>>) {
    if a.len().saturating_mul(b.len()) > MAX_PAIRS {
        out.extend(a.iter().map(|l| Line::Removed(l)));
        out.extend(b.iter().map(|l| Line::Added(l)));
        return;
    }
    // common[i * width + j]: how many lines a[i..] and b[j..] share.
    let width = b.len() + 1;
    let mut common = vec![0u32; (a.len() + 1) * width];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            common[i * width + j] = if a[i] == b[j] {
                common[(i + 1) * width + j + 1] + 1
            } else {
                common[(i + 1) * width + j].max(common[i * width + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i] == b[j] {
            out.push(Line::Same(&a[i]));
            (i, j) = (i + 1, j + 1);
        } else if j == b.len()
            || (i < a.len() && common[(i + 1) * width + j] >= common[i * width + j + 1])
        {
            out.push(Line::Removed(&a[i]));
            i += 1;
        } else {
            out.push(Line::Added(&b[j]));
            j += 1;
        }
    }
}

/// Replaces equal lines further than `context` from a change.
fn fold<'a>(lines: &[Line<'a>], context: usize) -> Vec<Line<'a>> {
    let mut keep = vec![false; lines.len()];
    for (i, line) in lines.iter().enumerate() {
        if !matches!(line, Line::Same(_)) {
            let last = (i + context).min(lines.len() - 1);
            keep[i.saturating_sub(context)..=last].fill(true);
        }
    }
    let mut out = Vec::new();
    for (line, keep) in lines.iter().zip(keep) {
        match out.last_mut() {
            _ if keep => out.push(*line),
            Some(Line::Skipped(n)) => *n += 1,
            _ => out.push(Line::Skipped(1)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::Line::{Added, Removed, Same, Skipped};
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        text.chars().map(String::from).collect()
    }

    #[test]
    fn shows_changes_with_context() {
        let (old, new) = (lines("abcdefgh"), lines("abcXefghi"));
        assert_eq!(
            diff(&old, &new, 1),
            [
                Skipped(2),
                Same("c"),
                Removed("d"),
                Added("X"),
                Same("e"),
                Skipped(2),
                Same("h"),
                Added("i")
            ]
        );
        assert!(diff(&old, &old, 1).is_empty());
        assert_eq!(diff(&[], &lines("a"), 3), [Added("a")]);
        assert_eq!(diff(&lines("a"), &[], 3), [Removed("a")]);
    }

    #[test]
    fn repeated_lines_do_not_overlap() {
        let (old, new) = (lines("aa"), lines("aaa"));
        assert_eq!(diff(&old, &new, 5), [Same("a"), Same("a"), Added("a")]);
    }

    #[test]
    fn huge_differences_become_one_block() {
        let make = |c: &str| -> Vec<String> { (0..2100).map(|i| format!("{c}{i}")).collect() };
        let (old, new) = (make("a"), make("b"));
        let found = diff(&old, &new, 3);
        assert_eq!(found.len(), 4200);
        assert!(matches!((found[2099], found[2100]), (Removed(_), Added(_))));
    }
}
