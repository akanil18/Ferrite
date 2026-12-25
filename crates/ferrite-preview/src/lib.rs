//! Preview workers: text/code, image, archive, Markdown and PDF.
//!
//! [`load`] picks a previewer from the file name and runs it on the calling
//! (worker) thread. Every previewer checks a [`CancelToken`] and gives up
//! early when the selection moves on.

use std::path::Path;
use std::sync::Arc;

use ferrite_core::jobs::CancelToken;

pub mod archive;
pub mod code;
pub mod image;
pub mod markdown;
pub mod math;
pub mod pdf;
pub mod text;

pub use archive::ArchivePreview;
pub use code::{Span, Tok};
pub use markdown::Block;

/// What the preview pane shows for a file.
#[derive(Clone, Debug, PartialEq)]
pub enum Preview {
    /// Plain text split into display lines (tabs expanded, long lines cut).
    Text { lines: Vec<String>, truncated: bool },
    /// Highlighted source: each line is a run of classified spans.
    Code {
        language: String,
        lines: Vec<Vec<Span>>,
        truncated: bool,
    },
    /// Markdown as formatted blocks.
    Markdown { blocks: Vec<Block>, truncated: bool },
    /// A decoded image (downscaled) or a rendered PDF page.
    Image(ImagePreview),
    /// Archive contents, listed without extracting.
    Archive(ArchivePreview),
    /// A known type that can't be shown here, with the reason.
    Unavailable(String),
    /// The file looks binary (contains NUL bytes).
    Binary,
    /// Zero-length file.
    Empty,
    /// The file could not be read.
    Failed(String),
}

/// Pixels ready for a texture: RGBA8, `size[0] x size[1]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImagePreview {
    /// Full resolution of the original.
    pub width: u32,
    pub height: u32,
    /// "PNG", "JPEG", "PDF page 1 of 12", ...
    pub label: String,
    pub size: [usize; 2],
    pub rgba: Arc<[u8]>,
}

impl Preview {
    /// Rough memory cost, for cache budgeting.
    pub fn weight(&self) -> usize {
        match self {
            Preview::Image(img) => img.rgba.len(),
            Preview::Text { lines, .. } => lines.iter().map(String::len).sum(),
            Preview::Code { lines, .. } => lines.iter().flatten().map(|s| s.text.len() + 8).sum(),
            Preview::Markdown { blocks, .. } => blocks.len() * 64,
            Preview::Archive(a) => a.entries.len() * 48,
            _ => 64,
        }
    }
}

/// Which previewer handles a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    Markdown,
    Image,
    Archive(archive::Format),
    Pdf,
}

/// Picks the previewer from the file name. Code vs plain text is decided
/// later, from the syntax definitions.
pub fn kind_for(path: &Path) -> Kind {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if let Some(format) = archive::Format::from_name(&name) {
        return Kind::Archive(format);
    }
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
    match ext {
        "md" | "markdown" | "mdown" | "mkd" => Kind::Markdown,
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "ico" | "tif" | "tiff" | "webp" | "tga"
        | "qoi" | "pnm" | "pbm" | "pgm" | "ppm" => Kind::Image,
        "pdf" => Kind::Pdf,
        _ => Kind::Text,
    }
}

/// Loads the right preview for `path`. Returns `None` if cancelled.
pub fn load(path: &Path, cancel: &CancelToken) -> Option<Preview> {
    match kind_for(path) {
        Kind::Image => image::load(path, cancel),
        Kind::Archive(format) => archive::load(path, format, cancel),
        Kind::Pdf => pdf::load(path, cancel),
        Kind::Markdown => match text::load_text(path, cancel, text::Limits::default())? {
            Preview::Text { lines, truncated } => Some(Preview::Markdown {
                blocks: markdown::parse(&lines.join("\n")),
                truncated,
            }),
            other => Some(other),
        },
        Kind::Text => match text::load_text(path, cancel, text::Limits::default())? {
            Preview::Text { lines, truncated } => code::highlight(path, lines, truncated, cancel),
            other => Some(other),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_by_name() {
        assert_eq!(kind_for(Path::new("a/README.md")), Kind::Markdown);
        assert_eq!(kind_for(Path::new("photo.JPG")), Kind::Image);
        assert_eq!(
            kind_for(Path::new("x.tar.gz")),
            Kind::Archive(archive::Format::TarGz)
        );
        assert_eq!(
            kind_for(Path::new("x.zip")),
            Kind::Archive(archive::Format::Zip)
        );
        assert_eq!(kind_for(Path::new("doc.pdf")), Kind::Pdf);
        assert_eq!(kind_for(Path::new("main.rs")), Kind::Text);
        assert_eq!(kind_for(Path::new("Makefile")), Kind::Text);
    }

    #[test]
    fn loads_code_and_markdown() {
        let tmp = tempfile::tempdir().unwrap();
        let rs = tmp.path().join("main.rs");
        std::fs::write(&rs, "fn main() {\n    // hi\n}\n").unwrap();
        let Some(Preview::Code {
            language, lines, ..
        }) = load(&rs, &CancelToken::new())
        else {
            panic!("expected code");
        };
        assert_eq!(language, "Rust");
        assert_eq!(lines.len(), 3);
        let md = tmp.path().join("notes.md");
        std::fs::write(&md, "# Title\n\nSome *text*.\n").unwrap();
        assert!(matches!(
            load(&md, &CancelToken::new()),
            Some(Preview::Markdown { .. })
        ));
        let txt = tmp.path().join("notes.unknownext");
        std::fs::write(&txt, "plain").unwrap();
        assert!(matches!(
            load(&txt, &CancelToken::new()),
            Some(Preview::Text { .. })
        ));
    }
}
