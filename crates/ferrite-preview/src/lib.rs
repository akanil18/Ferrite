//! Preview workers: text/code, image, archive, Markdown and PDF.
//!
//! [`load`] picks a previewer from the file name and runs it on the calling
//! (worker) thread. Every previewer checks a [`CancelToken`] and gives up
//! early when the selection moves on.

use std::path::Path;
use std::sync::Arc;

use ferrite_core::jobs::CancelToken;
use ferrite_core::remote;

pub mod archive;
pub mod code;
pub mod image;
pub mod limits;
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

/// Biggest image read out of an archive for a preview.
const MAX_ARCHIVED_IMAGE: usize = 64 << 20;

/// Biggest file fetched from a server just to preview it, where the
/// previewer needs all of it.
const MAX_REMOTE: u64 = 32 << 20;

/// A preview of a file on a server, by way of a temporary copy.
fn load_remote(path: &Path, cancel: &CancelToken) -> Option<Preview> {
    let max = match kind_for(path) {
        // One more byte tells the previewer that there is more.
        Kind::Text | Kind::Markdown => text::Limits::configured().max_bytes as u64 + 1,
        _ => match remote::stat(path) {
            Ok(Some(stat)) if stat.len > MAX_REMOTE => {
                return Some(Preview::Unavailable(
                    "Too large to fetch from the server for a preview".to_owned(),
                ));
            }
            _ => MAX_REMOTE,
        },
    };
    match remote::TempCopy::fetch(path, Some(max), cancel) {
        Ok(copy) => load(copy.path(), cancel),
        Err(_) if cancel.is_cancelled() => None,
        Err(e) => Some(Preview::Failed(e.to_string())),
    }
}

/// Loads the right preview for `path`. Returns `None` if cancelled.
pub fn load(path: &Path, cancel: &CancelToken) -> Option<Preview> {
    if remote::is_remote(path) {
        return load_remote(path, cancel);
    }
    if path.symlink_metadata().is_err()
        && let Some((archive, inner)) = ferrite_core::archive::split(path)
    {
        return load_archived(path, &archive, &inner, cancel);
    }
    // Reading an online-only cloud file would download it.
    if ferrite_core::cloud::is_online_only(path) {
        return Some(Preview::Unavailable(
            "Online-only file: open it to download it. Ferrite doesn't download \
             files just to preview them."
                .to_owned(),
        ));
    }
    match kind_for(path) {
        Kind::Image => image::load(path, cancel),
        Kind::Archive(format) => archive::load(path, format, cancel),
        Kind::Pdf => pdf::load(path, cancel),
        Kind::Markdown => match text::load_text(path, cancel, text::Limits::configured())? {
            Preview::Text { lines, truncated } => Some(Preview::Markdown {
                blocks: markdown::parse(&lines.join("\n")),
                truncated,
            }),
            other => Some(other),
        },
        Kind::Text => match text::load_text(path, cancel, text::Limits::configured())? {
            Preview::Text { lines, truncated } => code::highlight(path, lines, truncated, cancel),
            other => Some(other),
        },
    }
}

/// A preview of a file inside an archive, read from the archive.
fn load_archived(
    path: &Path,
    archive: &Path,
    inner: &str,
    cancel: &CancelToken,
) -> Option<Preview> {
    let limits = text::Limits::configured();
    let max = match kind_for(path) {
        Kind::Image => MAX_ARCHIVED_IMAGE,
        Kind::Archive(_) => {
            return Some(Preview::Unavailable(
                "An archive inside an archive: extract it to look inside".to_owned(),
            ));
        }
        Kind::Pdf => {
            return Some(Preview::Unavailable(
                "Extract this PDF to preview it".to_owned(),
            ));
        }
        Kind::Markdown | Kind::Text => limits.max_bytes,
    };
    let (bytes, more) = match ferrite_core::archive::read(archive, inner, max) {
        Ok(read) => read,
        Err(e) => return Some(Preview::Failed(e.to_string())),
    };
    if cancel.is_cancelled() {
        return None;
    }
    match kind_for(path) {
        Kind::Image if more => Some(Preview::Unavailable(
            "Too large to preview from inside the archive".to_owned(),
        )),
        Kind::Image => image::load_bytes(&bytes, cancel),
        Kind::Markdown => match text::from_bytes(&bytes, more, limits) {
            Preview::Text { lines, truncated } => Some(Preview::Markdown {
                blocks: markdown::parse(&lines.join("\n")),
                truncated,
            }),
            other => Some(other),
        },
        _ => match text::from_bytes(&bytes, more, limits) {
            Preview::Text { lines, truncated } => code::highlight(path, lines, truncated, cancel),
            other => Some(other),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_files_inside_archives() {
        use std::io::Write;
        let tmp = tempfile::tempdir().unwrap();
        let z = tmp.path().join("pack.zip");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&z).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("docs/a.md", opts).unwrap();
        zip.write_all(b"# Inside").unwrap();
        zip.start_file("src/main.rs", opts).unwrap();
        zip.write_all(b"fn main() {}").unwrap();
        zip.finish().unwrap();
        let cancel = CancelToken::new();
        assert!(matches!(
            load(&z.join("docs").join("a.md"), &cancel),
            Some(Preview::Markdown { .. })
        ));
        assert!(matches!(
            load(&z.join("src").join("main.rs"), &cancel),
            Some(Preview::Code { .. })
        ));
        assert!(matches!(
            load(&z.join("nope.txt"), &cancel),
            Some(Preview::Failed(_))
        ));
    }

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
