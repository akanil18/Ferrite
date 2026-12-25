//! Preview limits set in `config.toml` (`[preview]`), read by the preview
//! workers when a preview starts.

use std::path::PathBuf;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use ferrite_core::settings::PreviewSettings;

static TEXT_BYTES: AtomicUsize = AtomicUsize::new(256 * 1024);
static IMAGE_PIXELS: AtomicU64 = AtomicU64::new(120_000_000);
static PDF_LIBRARY: RwLock<Option<PathBuf>> = RwLock::new(None);

/// Uses `settings` for previews started from now on. Sizes are kept within
/// what a preview can hold in memory.
pub fn set(settings: &PreviewSettings) {
    let kb = settings.text_kb.clamp(1, 16 * 1024) as usize;
    TEXT_BYTES.store(kb * 1024, Ordering::Relaxed);
    let megapixels = u64::from(settings.image_megapixels.clamp(1, 1000));
    IMAGE_PIXELS.store(megapixels * 1_000_000, Ordering::Relaxed);
    if let Ok(mut slot) = PDF_LIBRARY.write() {
        let dir = &settings.pdf_library;
        *slot = (!dir.as_os_str().is_empty()).then(|| dir.clone());
    }
}

pub fn text_bytes() -> usize {
    TEXT_BYTES.load(Ordering::Relaxed)
}

pub fn image_pixels() -> u64 {
    IMAGE_PIXELS.load(Ordering::Relaxed)
}

pub fn pdf_library() -> Option<PathBuf> {
    PDF_LIBRARY.read().ok()?.clone()
}
