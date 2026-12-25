//! First-page PDF previews via pdfium (cargo feature `pdf`, on by default).
//! pdfium is a separate library that release builds ship next to the
//! executable. Ferrite looks for it in [`library_dirs`], then in the system
//! library path, and says where it looked when it is missing.

use std::path::{Path, PathBuf};

use ferrite_core::jobs::CancelToken;

use crate::Preview;

/// Shown when PDF support was left out of the build.
pub const NOT_BUILT: &str = "PDF preview is not built in. Build Ferrite with `--features pdf` \
     and put the pdfium library next to it.";

/// Shown when the pdfium library can't be loaded.
pub const NO_LIBRARY: &str = "PDF preview needs the pdfium library (pdfium.dll, libpdfium.so or \
     libpdfium.dylib), which release builds include. Get it from \
     github.com/bblanchon/pdfium-binaries and put it in one of these folders:";

/// Folders searched for pdfium, in order: `$FERRITE_PDFIUM` (a folder or
/// the library file's folder), next to the executable, the install layouts
/// of the packages (`../lib/ferrite` on Linux, `../Frameworks` in a macOS
/// app bundle), and `pdfium` in the config dir.
pub fn library_dirs(
    exe: Option<&Path>,
    env: Option<PathBuf>,
    config: Option<PathBuf>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(env) = env {
        let is_file = env.extension().is_some();
        dirs.push(match (is_file, env.parent()) {
            (true, Some(parent)) => parent.to_path_buf(),
            _ => env,
        });
    }
    if let Some(dir) = exe.and_then(Path::parent) {
        dirs.push(dir.to_path_buf());
        if let Some(up) = dir.parent() {
            dirs.push(up.join("lib").join("ferrite"));
            dirs.push(up.join("Frameworks"));
        }
    }
    if let Some(config) = config {
        dirs.push(config.join("pdfium"));
    }
    dirs
}

/// [`library_dirs`] for this process.
fn search_dirs() -> Vec<PathBuf> {
    let mut dirs = library_dirs(
        std::env::current_exe().ok().as_deref(),
        std::env::var_os("FERRITE_PDFIUM").map(PathBuf::from),
        ferrite_core::config::config_dir(),
    );
    if let Some(set) = crate::limits::pdf_library() {
        dirs.insert(0, set);
    }
    dirs
}

/// The missing-library message with the folders searched.
fn missing() -> String {
    let dirs: Vec<String> = search_dirs()
        .iter()
        .map(|d| format!("\n  {}", d.display()))
        .collect();
    format!("{NO_LIBRARY}{}", dirs.concat())
}

#[cfg(not(feature = "pdf"))]
pub fn load(_path: &Path, _cancel: &CancelToken) -> Option<Preview> {
    Some(Preview::Unavailable(NOT_BUILT.to_owned()))
}

#[cfg(feature = "pdf")]
pub fn load(path: &Path, cancel: &CancelToken) -> Option<Preview> {
    use pdfium_render::prelude::*;

    let bindings = search_dirs()
        .iter()
        .map(Pdfium::pdfium_platform_library_name_at_path)
        .filter(|file| file.is_file())
        .find_map(|file| Pdfium::bind_to_library(file).ok())
        .or_else(|| Pdfium::bind_to_system_library().ok());
    let Some(bindings) = bindings else {
        return Some(Preview::Unavailable(missing()));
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
    fn pdfium_is_looked_for_in_the_usual_places() {
        let exe = Path::new("/opt/ferrite/bin/ferrite");
        let dirs = library_dirs(
            Some(exe),
            Some(PathBuf::from("/x/libpdfium.so")),
            Some(PathBuf::from("/home/me/.config/ferrite")),
        );
        let want: Vec<PathBuf> = [
            "/x",
            "/opt/ferrite/bin",
            "/opt/ferrite/lib/ferrite",
            "/opt/ferrite/Frameworks",
            "/home/me/.config/ferrite/pdfium",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(dirs, want);
        // A folder in the variable is used as is.
        let dirs = library_dirs(None, Some(PathBuf::from("/libs")), None);
        assert_eq!(dirs, [PathBuf::from("/libs")]);
    }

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
