//! First-page PDF previews via pdfium (cargo feature `pdf`). pdfium is a
//! separate library: Ferrite looks for it next to its executable, then in
//! the system library path, and says so clearly when it is missing.

use std::path::Path;

use ferrite_core::jobs::CancelToken;

use crate::Preview;

/// Shown when PDF support was left out of the build.
pub const NOT_BUILT: &str = "PDF preview is not built in. Build Ferrite with `--features pdf` \
     and put the pdfium library next to it.";

/// Shown when the pdfium library can't be loaded.
pub const NO_LIBRARY: &str = "PDF preview needs the pdfium library (pdfium.dll, libpdfium.so or \
     libpdfium.dylib). Put it next to the Ferrite executable or install it system-wide.";

#[cfg(not(feature = "pdf"))]
pub fn load(_path: &Path, _cancel: &CancelToken) -> Option<Preview> {
    Some(Preview::Unavailable(NOT_BUILT.to_owned()))
}

#[cfg(feature = "pdf")]
pub fn load(path: &Path, cancel: &CancelToken) -> Option<Preview> {
    use pdfium_render::prelude::*;

    let bindings = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .map(|dir| Pdfium::bind_to_library(Pdfium::pdfium_platform_library_name_at_path(&dir)))
        .and_then(Result::ok)
        .or_else(|| Pdfium::bind_to_system_library().ok());
    let Some(bindings) = bindings else {
        return Some(Preview::Unavailable(NO_LIBRARY.to_owned()));
    };
    let pdfium = Pdfium::new(bindings);
    let render = || -> Result<Preview, PdfiumError> {
        let document = pdfium.load_pdf_from_file(path, None)?;
        let pages = document.pages();
        let count = pages.len();
        let page = pages.first()?;
        let (w, h) = (page.width().value, page.height().value);
        let config = PdfRenderConfig::new()
            .set_target_width(crate::image::MAX_SIDE as i32)
            .set_maximum_height(crate::image::MAX_SIDE as i32);
        let image = page.render_with_config(&config)?.as_image()?;
        let label = format!("PDF · page 1 of {count}");
        Ok(Preview::Image(crate::image::to_preview(
            &image,
            w.round() as u32,
            h.round() as u32,
            label,
        )))
    };
    if cancel.is_cancelled() {
        return None;
    }
    Some(render().unwrap_or_else(|e| Preview::Failed(format!("Can't render this PDF: {e}"))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explains_when_pdf_is_unavailable() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("a.pdf");
        std::fs::write(&path, b"%PDF-1.4").unwrap();
        // Without the feature (or without pdfium) the message says what to do.
        if let Some(Preview::Unavailable(msg)) = load(&path, &CancelToken::new()) {
            assert!(msg.contains("pdf"));
        }
    }
}
