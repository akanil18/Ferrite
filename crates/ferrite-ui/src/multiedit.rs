//! A small multi-cursor text buffer for bulk rename: every edit applies at
//! every cursor. Columns count characters, not bytes.

/// A caret position: line and character column.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Caret {
    pub line: usize,
    pub col: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MultiEdit {
    pub lines: Vec<String>,
    /// Sorted, no duplicates, never empty.
    carets: Vec<Caret>,
}

fn char_len(s: &str) -> usize {
    s.chars().count()
}

fn byte_at(s: &str, col: usize) -> usize {
    s.char_indices().nth(col).map_or(s.len(), |(i, _)| i)
}

impl MultiEdit {
    pub fn new(lines: Vec<String>) -> Self {
        let lines = if lines.is_empty() {
            vec![String::new()]
        } else {
            lines
        };
        let col = char_len(&lines[0]);
        Self {
            lines,
            carets: vec![Caret { line: 0, col }],
        }
    }

    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    /// Swaps in new lines (same count or not), keeping carets in range.
    pub fn replace_lines(&mut self, lines: Vec<String>) {
        if !lines.is_empty() {
            self.lines = lines;
            self.normalize();
        }
    }

    pub fn carets(&self) -> &[Caret] {
        &self.carets
    }

    fn clamp(&self, c: Caret) -> Caret {
        let line = c.line.min(self.lines.len() - 1);
        Caret {
            line,
            col: c.col.min(char_len(&self.lines[line])),
        }
    }

    fn normalize(&mut self) {
        let clamped: Vec<Caret> = self.carets.iter().map(|c| self.clamp(*c)).collect();
        self.carets = clamped;
        self.carets.sort();
        self.carets.dedup();
        if self.carets.is_empty() {
            self.carets.push(Caret { line: 0, col: 0 });
        }
    }

    /// Replaces all carets with one.
    pub fn set_caret(&mut self, caret: Caret) {
        self.carets = vec![caret];
        self.normalize();
    }

    /// Adds a caret (Alt+click).
    pub fn add_caret(&mut self, caret: Caret) {
        self.carets.push(caret);
        self.normalize();
    }

    /// Adds a caret on the line below the last one (or above the first).
    pub fn add_caret_vertical(&mut self, down: bool) {
        let edge = if down {
            self.carets.last()
        } else {
            self.carets.first()
        };
        let Some(&c) = edge else { return };
        let line = if down {
            (c.line + 1).min(self.lines.len() - 1)
        } else {
            c.line.saturating_sub(1)
        };
        self.add_caret(Caret { line, col: c.col });
    }

    /// Puts one caret on every line, at the end of the name before its
    /// extension (handy for adding a suffix to every name).
    pub fn caret_on_every_line(&mut self) {
        self.carets = self
            .lines
            .iter()
            .enumerate()
            .map(|(line, text)| {
                let col = match text.rfind('.') {
                    Some(i) if i > 0 => char_len(&text[..i]),
                    _ => char_len(text),
                };
                Caret { line, col }
            })
            .collect();
        self.normalize();
    }

    /// Inserts text at every caret. With several carets, a pasted block with
    /// one line per caret is spread across them; other newlines become spaces.
    pub fn insert(&mut self, text: &str) {
        let pieces: Vec<&str> = text.split('\n').map(|l| l.trim_end_matches('\r')).collect();
        if pieces.len() > 1 && self.carets.len() == 1 {
            self.insert_multiline(&pieces);
            return;
        }
        let per_caret: Vec<String> = if pieces.len() == self.carets.len() && pieces.len() > 1 {
            pieces.iter().map(|s| s.to_string()).collect()
        } else {
            vec![pieces.join(" "); self.carets.len()]
        };
        // Right to left so earlier columns stay valid; then shift carets.
        let mut shifts: Vec<usize> = vec![0; self.carets.len()];
        for (i, c) in self.carets.iter().enumerate().rev() {
            let line = &mut self.lines[c.line];
            let at = byte_at(line, c.col);
            line.insert_str(at, &per_caret[i]);
        }
        for i in 0..self.carets.len() {
            let c = self.carets[i];
            shifts[i] = self.carets[..=i]
                .iter()
                .enumerate()
                .filter(|(_, o)| o.line == c.line)
                .map(|(j, _)| char_len(&per_caret[j]))
                .sum();
        }
        for (c, s) in self.carets.iter_mut().zip(shifts) {
            c.col += s;
        }
        self.normalize();
    }

    fn insert_multiline(&mut self, pieces: &[&str]) {
        let c = self.carets[0];
        let line = self.lines[c.line].clone();
        let at = byte_at(&line, c.col);
        let (head, tail) = line.split_at(at);
        let mut new_lines: Vec<String> = pieces.iter().map(|p| p.to_string()).collect();
        new_lines[0] = format!("{head}{}", new_lines[0]);
        let last = new_lines.len() - 1;
        let caret_col = char_len(&new_lines[last]);
        new_lines[last].push_str(tail);
        let line_count = new_lines.len();
        self.lines.splice(c.line..=c.line, new_lines);
        self.carets = vec![Caret {
            line: c.line + line_count - 1,
            col: caret_col,
        }];
    }

    /// Deletes the character before every caret (not across lines).
    pub fn backspace(&mut self) {
        self.delete_at(|c| (c.col > 0).then(|| c.col - 1), true);
    }

    /// Deletes the character after every caret (not across lines).
    pub fn delete(&mut self) {
        let lens: Vec<usize> = self.lines.iter().map(|l| char_len(l)).collect();
        self.delete_at(|c| (c.col < lens[c.line]).then_some(c.col), false);
    }

    fn delete_at(&mut self, target: impl Fn(&Caret) -> Option<usize>, before: bool) {
        let mut removed: Vec<Caret> = Vec::new();
        for c in self.carets.iter().rev() {
            if let Some(col) = target(c) {
                let line = &mut self.lines[c.line];
                let at = byte_at(line, col);
                line.remove(at);
                removed.push(Caret { line: c.line, col });
            }
        }
        for c in &mut self.carets {
            let shift = removed
                .iter()
                .filter(|r| r.line == c.line && (r.col < c.col || (before && r.col + 1 == c.col)))
                .count();
            c.col = c.col.saturating_sub(shift);
        }
        self.normalize();
    }

    pub fn move_left(&mut self) {
        self.carets
            .iter_mut()
            .for_each(|c| c.col = c.col.saturating_sub(1));
        self.normalize();
    }

    pub fn move_right(&mut self) {
        self.carets.iter_mut().for_each(|c| c.col += 1);
        self.normalize();
    }

    pub fn move_vertical(&mut self, down: bool) {
        let last = self.lines.len() - 1;
        for c in &mut self.carets {
            c.line = if down {
                (c.line + 1).min(last)
            } else {
                c.line.saturating_sub(1)
            };
        }
        self.normalize();
    }

    pub fn home(&mut self) {
        self.carets.iter_mut().for_each(|c| c.col = 0);
        self.normalize();
    }

    pub fn end(&mut self) {
        let lens: Vec<usize> = self.lines.iter().map(|l| char_len(l)).collect();
        self.carets.iter_mut().for_each(|c| c.col = lens[c.line]);
        self.normalize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ed(lines: &[&str]) -> MultiEdit {
        MultiEdit::new(lines.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn single_caret_typing() {
        let mut e = ed(&["abc"]);
        e.insert("d");
        assert_eq!(e.text(), "abcd");
        e.home();
        e.insert("x");
        assert_eq!(e.text(), "xabcd");
        e.backspace();
        e.delete();
        assert_eq!(e.text(), "bcd");
    }

    #[test]
    fn typing_at_every_line() {
        let mut e = ed(&["one.txt", "two.txt", "three.md"]);
        e.caret_on_every_line();
        e.insert("_v2");
        assert_eq!(e.lines, ["one_v2.txt", "two_v2.txt", "three_v2.md"]);
        e.backspace();
        e.backspace();
        e.backspace();
        assert_eq!(e.lines, ["one.txt", "two.txt", "three.md"]);
    }

    #[test]
    fn two_carets_on_one_line() {
        let mut e = ed(&["ab"]);
        e.set_caret(Caret { line: 0, col: 0 });
        e.add_caret(Caret { line: 0, col: 1 });
        e.insert("-");
        assert_eq!(e.text(), "-a-b");
        assert_eq!(
            e.carets(),
            [Caret { line: 0, col: 1 }, Caret { line: 0, col: 3 }]
        );
        e.backspace();
        assert_eq!(e.text(), "ab");
        assert_eq!(
            e.carets(),
            [Caret { line: 0, col: 0 }, Caret { line: 0, col: 1 }]
        );
    }

    #[test]
    fn add_caret_below_and_above() {
        let mut e = ed(&["aa", "bb", "cc"]);
        e.set_caret(Caret { line: 0, col: 1 });
        e.add_caret_vertical(true);
        e.add_caret_vertical(true);
        e.add_caret_vertical(true); // already at the last line: no duplicate
        assert_eq!(e.carets().len(), 3);
        e.insert("X");
        assert_eq!(e.lines, ["aXa", "bXb", "cXc"]);
        e.set_caret(Caret { line: 2, col: 0 });
        e.add_caret_vertical(false);
        assert_eq!(e.carets().len(), 2);
    }

    #[test]
    fn carets_merge_when_they_meet() {
        let mut e = ed(&["abc"]);
        e.set_caret(Caret { line: 0, col: 1 });
        e.add_caret(Caret { line: 0, col: 2 });
        e.home();
        assert_eq!(e.carets().len(), 1);
    }

    #[test]
    fn edits_do_not_cross_lines() {
        let mut e = ed(&["a", "b"]);
        e.set_caret(Caret { line: 1, col: 0 });
        e.backspace();
        assert_eq!(e.lines, ["a", "b"]);
        e.end();
        e.delete();
        assert_eq!(e.lines, ["a", "b"]);
    }

    #[test]
    fn paste_spreads_lines_across_carets() {
        let mut e = ed(&["a", "b"]);
        e.caret_on_every_line();
        e.insert("1\n2");
        assert_eq!(e.lines, ["a1", "b2"]);
        e.insert("x\ny\nz"); // count mismatch: newlines become spaces
        assert_eq!(e.lines, ["a1x y z", "b2x y z"]);
    }

    #[test]
    fn multiline_paste_with_one_caret_splits_lines() {
        let mut e = ed(&["ab"]);
        e.set_caret(Caret { line: 0, col: 1 });
        e.insert("1\r\n2");
        assert_eq!(e.lines, ["a1", "2b"]);
        assert_eq!(e.carets(), [Caret { line: 1, col: 1 }]);
    }

    #[test]
    fn unicode_columns_are_characters() {
        let mut e = ed(&["héllo"]);
        e.set_caret(Caret { line: 0, col: 2 });
        e.insert("X");
        assert_eq!(e.text(), "héXllo");
        e.backspace();
        e.backspace();
        assert_eq!(e.text(), "hllo");
    }

    #[test]
    fn movement_is_clamped() {
        let mut e = ed(&["abc", "x"]);
        e.set_caret(Caret { line: 0, col: 3 });
        e.move_vertical(true);
        assert_eq!(e.carets(), [Caret { line: 1, col: 1 }]);
        e.move_right();
        assert_eq!(e.carets(), [Caret { line: 1, col: 1 }]);
        e.move_vertical(true);
        assert_eq!(e.carets()[0].line, 1);
        e.set_caret(Caret { line: 9, col: 9 });
        assert_eq!(e.carets(), [Caret { line: 1, col: 1 }]);
    }
}
