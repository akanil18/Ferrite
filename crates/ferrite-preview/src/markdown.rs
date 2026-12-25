//! Markdown as a flat list of formatted blocks the UI can lay out.

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

/// Inline formatting of a run of text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub link: bool,
    pub strike: bool,
    /// Inline math, already turned into Unicode.
    pub math: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub text: String,
    pub style: Style,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    Heading {
        level: u8,
        runs: Vec<Run>,
    },
    Paragraph {
        runs: Vec<Run>,
    },
    /// A list item; `marker` is "•", "3." or a checkbox.
    Item {
        depth: u8,
        marker: String,
        runs: Vec<Run>,
    },
    Quote {
        runs: Vec<Run>,
    },
    Code {
        language: String,
        lines: Vec<String>,
    },
    /// One table row, cells already split.
    Row {
        header: bool,
        cells: Vec<String>,
    },
    Rule,
    /// Display math (`$$...$$`), already turned into Unicode.
    Math {
        text: String,
    },
}

/// What text is being collected into.
enum Open {
    Heading(u8),
    Paragraph,
    Item(u8, String),
    Code(String),
}

struct Builder {
    blocks: Vec<Block>,
    runs: Vec<Run>,
    style: Style,
    open: Option<Open>,
    /// Ordered-list counters (None = bullets), one per nesting level.
    lists: Vec<Option<u64>>,
    quote: u32,
    code: String,
    cells: Vec<String>,
    in_head: bool,
}

impl Builder {
    fn text(&mut self, text: &str) {
        if let Some(Open::Code(_)) = self.open {
            self.code.push_str(text);
            return;
        }
        if let Some(cell) = self.cells.last_mut().filter(|_| self.open.is_none()) {
            cell.push_str(text);
            return;
        }
        match self.runs.last_mut() {
            Some(last) if last.style == self.style => last.text.push_str(text),
            _ => self.runs.push(Run {
                text: text.to_owned(),
                style: self.style,
            }),
        }
    }

    /// Ends the block being collected, if it has content.
    fn flush(&mut self) {
        let runs = std::mem::take(&mut self.runs);
        let block = match self.open.take() {
            Some(Open::Heading(level)) => Block::Heading { level, runs },
            Some(Open::Item(depth, marker)) => Block::Item {
                depth,
                marker,
                runs,
            },
            Some(Open::Code(language)) => Block::Code {
                language,
                lines: std::mem::take(&mut self.code)
                    .trim_end_matches('\n')
                    .lines()
                    .map(str::to_owned)
                    .collect(),
            },
            Some(Open::Paragraph) | None if runs.is_empty() => return,
            Some(Open::Paragraph) | None if self.quote > 0 => Block::Quote { runs },
            Some(Open::Paragraph) | None => Block::Paragraph { runs },
        };
        self.blocks.push(block);
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            Tag::Heading { level, .. } => {
                self.flush();
                self.open = Some(Open::Heading(heading_level(level)));
            }
            Tag::Paragraph => {
                // Paragraphs inside a list item continue the item.
                if !matches!(self.open, Some(Open::Item(..))) {
                    self.flush();
                    self.open = Some(Open::Paragraph);
                }
            }
            Tag::List(start) => {
                self.flush();
                self.lists.push(start);
            }
            Tag::Item => {
                self.flush();
                let depth = self.lists.len().saturating_sub(1) as u8;
                let marker = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        *n += 1;
                        format!("{}.", *n - 1)
                    }
                    _ => "•".to_owned(),
                };
                self.open = Some(Open::Item(depth, marker));
            }
            Tag::BlockQuote(_) => {
                self.flush();
                self.quote += 1;
            }
            Tag::CodeBlock(kind) => {
                self.flush();
                let language = match kind {
                    CodeBlockKind::Fenced(lang) => lang.to_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                self.open = Some(Open::Code(language));
            }
            Tag::TableHead => self.in_head = true,
            Tag::TableRow => self.cells.clear(),
            Tag::TableCell => self.cells.push(String::new()),
            Tag::Emphasis => self.style.italic = true,
            Tag::Strong => self.style.bold = true,
            Tag::Strikethrough => self.style.strike = true,
            Tag::Link { .. } => self.style.link = true,
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Heading(_) | TagEnd::Paragraph | TagEnd::CodeBlock => {
                if !matches!(self.open, Some(Open::Item(..))) {
                    self.flush();
                }
            }
            TagEnd::Item => self.flush(),
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.quote = self.quote.saturating_sub(1);
            }
            TagEnd::TableHead => {
                self.end_row();
                self.in_head = false;
            }
            TagEnd::TableRow => self.end_row(),
            TagEnd::Emphasis => self.style.italic = false,
            TagEnd::Strong => self.style.bold = false,
            TagEnd::Strikethrough => self.style.strike = false,
            TagEnd::Link => self.style.link = false,
            _ => {}
        }
    }

    fn end_row(&mut self) {
        let cells = std::mem::take(&mut self.cells);
        if !cells.is_empty() {
            self.blocks.push(Block::Row {
                header: self.in_head,
                cells,
            });
        }
    }
}

fn heading_level(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

/// Parses Markdown (CommonMark plus tables, strikethrough, task lists).
pub fn parse(text: &str) -> Vec<Block> {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_MATH;
    let mut b = Builder {
        blocks: Vec::new(),
        runs: Vec::new(),
        style: Style::default(),
        open: None,
        lists: Vec::new(),
        quote: 0,
        code: String::new(),
        cells: Vec::new(),
        in_head: false,
    };
    for event in Parser::new_ext(text, options) {
        match event {
            Event::Start(tag) => b.start(tag),
            Event::End(tag) => b.end(tag),
            Event::Text(t) => b.text(&t),
            Event::Code(t) => {
                let saved = b.style;
                b.style.code = true;
                b.text(&t);
                b.style = saved;
            }
            Event::SoftBreak => b.text(" "),
            Event::HardBreak => b.text("\n"),
            Event::Rule => {
                b.flush();
                b.blocks.push(Block::Rule);
            }
            Event::TaskListMarker(done) => {
                if let Some(Open::Item(_, marker)) = &mut b.open {
                    *marker = if done { "☑" } else { "☐" }.to_owned();
                }
            }
            Event::InlineMath(t) => {
                let saved = b.style;
                b.style.math = true;
                b.text(&crate::math::to_unicode(&t));
                b.style = saved;
            }
            Event::DisplayMath(t) => {
                // A display formula on its own line ends the paragraph
                // around it (which continues after it).
                let reopen = match &b.open {
                    Some(Open::Paragraph) => Some(Open::Paragraph),
                    Some(Open::Item(depth, _)) => Some(Open::Item(*depth, String::new())),
                    _ => None,
                };
                b.flush();
                b.blocks.push(Block::Math {
                    text: crate::math::to_unicode(&t),
                });
                b.open = reopen;
            }
            Event::Html(t) | Event::InlineHtml(t) => b.text(&t),
            _ => {}
        }
    }
    b.flush();
    b.blocks
}

/// The plain text of some runs.
pub fn plain(runs: &[Run]) -> String {
    runs.iter().map(|r| r.text.as_str()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn math_becomes_unicode() {
        let blocks = parse("Area is $\\pi r^2$.\n\n$$\\sum_{i=1}^{n} i$$\n");
        let Block::Paragraph { runs } = &blocks[0] else {
            panic!("{blocks:?}");
        };
        assert_eq!(plain(runs), "Area is π r².");
        assert!(runs.iter().any(|r| r.style.math && r.text == "π r²"));
        assert!(blocks.contains(&Block::Math {
            text: "∑_(i=1)^n i".to_owned()
        }));
    }

    #[test]
    fn parses_common_blocks() {
        let md = "# Ferrite\n\nA **fast** file explorer, `cargo run`.\n\n\
                  - one\n- two\n  1. nested\n\n> quoted\n\n```rust\nfn main() {}\n```\n\n---\n\n\
                  | a | b |\n|---|---|\n| 1 | 2 |\n\n- [x] done\n";
        let blocks = parse(md);
        assert_eq!(
            blocks[0],
            Block::Heading {
                level: 1,
                runs: vec![Run {
                    text: "Ferrite".into(),
                    style: Style::default()
                }]
            }
        );
        let Block::Paragraph { runs } = &blocks[1] else {
            panic!("{:?}", blocks[1])
        };
        assert_eq!(plain(runs), "A fast file explorer, cargo run.");
        assert!(runs.iter().any(|r| r.style.bold && r.text == "fast"));
        assert!(runs.iter().any(|r| r.style.code && r.text == "cargo run"));
        assert!(matches!(&blocks[2], Block::Item { depth: 0, marker, .. } if marker == "•"));
        assert!(matches!(&blocks[4], Block::Item { depth: 1, marker, .. } if marker == "1."));
        assert!(matches!(&blocks[5], Block::Quote { runs } if plain(runs) == "quoted"));
        assert_eq!(
            blocks[6],
            Block::Code {
                language: "rust".into(),
                lines: vec!["fn main() {}".into()]
            }
        );
        assert_eq!(blocks[7], Block::Rule);
        assert_eq!(
            blocks[8],
            Block::Row {
                header: true,
                cells: vec!["a".into(), "b".into()]
            }
        );
        assert_eq!(
            blocks[9],
            Block::Row {
                header: false,
                cells: vec!["1".into(), "2".into()]
            }
        );
        assert!(matches!(&blocks[10], Block::Item { marker, .. } if marker == "☑"));
    }
}
