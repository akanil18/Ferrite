//! Syntax highlighting with syntect. Tokens are classified into a few
//! [`Tok`] kinds rather than colored here, so the UI maps them to Ferrite's
//! theme. The trick: a syntect theme whose "colors" are token ids.

use std::path::Path;
use std::str::FromStr;
use std::sync::OnceLock;

use ferrite_core::jobs::CancelToken;
use syntect::easy::HighlightLines;
use syntect::highlighting::{
    Color, ScopeSelectors, StyleModifier, Theme, ThemeItem, ThemeSettings,
};
use syntect::parsing::{SyntaxReference, SyntaxSet};

use crate::Preview;

/// Lines highlighted; longer files show the rest as truncated.
const MAX_LINES: usize = 3000;

/// Token kinds the UI colors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tok {
    Plain,
    Comment,
    Keyword,
    String,
    Number,
    Function,
    Type,
    Tag,
    Attribute,
    Punctuation,
    Heading,
}

const TOKS: [Tok; 11] = [
    Tok::Plain,
    Tok::Comment,
    Tok::Keyword,
    Tok::String,
    Tok::Number,
    Tok::Function,
    Tok::Type,
    Tok::Tag,
    Tok::Attribute,
    Tok::Punctuation,
    Tok::Heading,
];

/// A run of text of one kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub tok: Tok,
}

/// Scope selectors for each kind, most specific last (later rules win).
const RULES: &[(&str, Tok)] = &[
    ("comment, punctuation.definition.comment", Tok::Comment),
    ("string, punctuation.definition.string", Tok::String),
    (
        "constant.numeric, constant.language, constant.character",
        Tok::Number,
    ),
    ("keyword, storage, keyword.operator.word", Tok::Keyword),
    ("keyword.operator", Tok::Punctuation),
    (
        "entity.name.function, support.function, meta.function-call variable.function",
        Tok::Function,
    ),
    (
        "entity.name.type, entity.name.class, entity.name.struct, entity.name.enum, support.type, support.class, storage.type.numeric",
        Tok::Type,
    ),
    ("entity.name.tag", Tok::Tag),
    (
        "entity.other.attribute-name, meta.attribute, variable.other.member",
        Tok::Attribute,
    ),
    ("punctuation", Tok::Punctuation),
    ("markup.heading, entity.name.section", Tok::Heading),
];

fn color(tok: Tok) -> Color {
    let id = TOKS.iter().position(|t| *t == tok).unwrap_or(0) as u8;
    Color {
        r: id,
        g: 0,
        b: 0,
        a: 0xFF,
    }
}

fn tok_of(c: Color) -> Tok {
    TOKS.get(c.r as usize).copied().unwrap_or(Tok::Plain)
}

fn syntaxes() -> &'static SyntaxSet {
    static SET: OnceLock<SyntaxSet> = OnceLock::new();
    SET.get_or_init(SyntaxSet::load_defaults_nonewlines)
}

fn theme() -> &'static Theme {
    static THEME: OnceLock<Theme> = OnceLock::new();
    THEME.get_or_init(|| Theme {
        settings: ThemeSettings {
            foreground: Some(color(Tok::Plain)),
            ..Default::default()
        },
        scopes: RULES
            .iter()
            .filter_map(|(selector, tok)| {
                Some(ThemeItem {
                    scope: ScopeSelectors::from_str(selector).ok()?,
                    style: StyleModifier {
                        foreground: Some(color(*tok)),
                        background: None,
                        font_style: None,
                    },
                })
            })
            .collect(),
        ..Default::default()
    })
}

/// The syntax for a file: by extension, then by name, then by first line.
fn syntax_for<'a>(
    set: &'a SyntaxSet,
    path: &Path,
    first_line: &str,
) -> Option<&'a SyntaxReference> {
    let name = path.file_name()?.to_string_lossy();
    let ext = name.rsplit_once('.').map(|(_, e)| e);
    ext.and_then(|e| set.find_syntax_by_extension(e))
        .or_else(|| set.find_syntax_by_extension(&name))
        .or_else(|| set.find_syntax_by_first_line(first_line))
        .filter(|s| s.name != "Plain Text")
}

/// Highlights `lines` if a syntax matches the file, else returns them as
/// plain text. `None` if cancelled.
pub fn highlight(
    path: &Path,
    lines: Vec<String>,
    truncated: bool,
    cancel: &CancelToken,
) -> Option<Preview> {
    let set = syntaxes();
    let Some(syntax) = syntax_for(set, path, lines.first().map_or("", String::as_str)) else {
        return Some(Preview::Text { lines, truncated });
    };
    let mut highlighter = HighlightLines::new(syntax, theme());
    let mut out = Vec::with_capacity(lines.len().min(MAX_LINES));
    for line in lines.iter().take(MAX_LINES) {
        if cancel.is_cancelled() {
            return None;
        }
        let spans = match highlighter.highlight_line(line, set) {
            Ok(regions) => merge(
                regions
                    .into_iter()
                    .map(|(style, text)| (tok_of(style.foreground), text)),
            ),
            Err(_) => vec![Span {
                text: line.clone(),
                tok: Tok::Plain,
            }],
        };
        out.push(spans);
    }
    Some(Preview::Code {
        language: syntax.name.clone(),
        truncated: truncated || lines.len() > MAX_LINES,
        lines: out,
    })
}

/// Joins neighbouring regions of the same kind.
fn merge<'a>(regions: impl Iterator<Item = (Tok, &'a str)>) -> Vec<Span> {
    let mut spans: Vec<Span> = Vec::new();
    for (tok, text) in regions {
        if text.is_empty() {
            continue;
        }
        match spans.last_mut() {
            Some(last) if last.tok == tok => last.text.push_str(text),
            _ => spans.push(Span {
                text: text.to_owned(),
                tok,
            }),
        }
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(name: &str, src: &str) -> Vec<Vec<Span>> {
        let lines = src.lines().map(str::to_owned).collect();
        match highlight(Path::new(name), lines, false, &CancelToken::new()) {
            Some(Preview::Code { lines, .. }) => lines,
            other => panic!("{other:?}"),
        }
    }

    fn kinds(line: &[Span]) -> Vec<(String, Tok)> {
        line.iter()
            .filter(|s| !s.text.trim().is_empty())
            .map(|s| (s.text.trim().to_owned(), s.tok))
            .collect()
    }

    #[test]
    fn classifies_rust_tokens() {
        let lines = code("main.rs", "// note\nfn main() { let x = \"hi\"; }");
        assert_eq!(lines[0][0].tok, Tok::Comment);
        let k = kinds(&lines[1]);
        assert!(k.contains(&("fn".into(), Tok::Keyword)), "{k:?}");
        assert!(k.contains(&("main".into(), Tok::Function)), "{k:?}");
        assert!(
            k.iter()
                .any(|(t, tok)| t.contains("hi") && *tok == Tok::String),
            "{k:?}"
        );
        // Spans cover the whole line.
        let text: String = lines[1].iter().map(|s| s.text.as_str()).collect();
        assert_eq!(text, "fn main() { let x = \"hi\"; }");
    }

    #[test]
    fn unknown_files_stay_plain_and_shebangs_are_detected() {
        let lines = vec!["just words".to_owned()];
        assert!(matches!(
            highlight(Path::new("notes.zzz"), lines, false, &CancelToken::new()),
            Some(Preview::Text { .. })
        ));
        let script = code("run", "#!/bin/bash\necho hi");
        assert_eq!(script.len(), 2);
    }

    #[test]
    fn cancelled_returns_none() {
        let token = CancelToken::new();
        token.cancel();
        assert!(highlight(Path::new("a.rs"), vec!["fn x() {}".into()], false, &token).is_none());
    }
}
