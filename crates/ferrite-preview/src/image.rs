//! Image previews: decode and downscale off-thread; the UI turns the pixels
//! into a texture.

use std::path::Path;
use std::sync::Arc;

use ferrite_core::jobs::CancelToken;
use image::{DynamicImage, ImageReader};

use crate::{ImagePreview, Preview};

/// Longest side of the pixels sent to the UI.
pub const MAX_SIDE: u32 = 1600;
/// Images with more pixels than this are not decoded (memory).
const MAX_PIXELS: u64 = 120_000_000;

/// Loads an image preview. `None` if cancelled.
pub fn load(path: &Path, cancel: &CancelToken) -> Option<Preview> {
    match decode(path, cancel) {
        Ok(preview) => preview,
        Err(err) => Some(Preview::Failed(format!("Can't decode this image: {err}"))),
    }
}

/// An image preview from bytes in memory (a file inside an archive).
pub fn load_bytes(bytes: &[u8], cancel: &CancelToken) -> Option<Preview> {
    let open = || -> Result<ImageReader<std::io::Cursor<&[u8]>>, String> {
        ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| e.to_string())
    };
    match decode_with(open, cancel) {
        Ok(preview) => preview,
        Err(err) => Some(Preview::Failed(format!("Can't decode this image: {err}"))),
    }
}

/// Width, height and format of an image file, read from its header only.
pub fn dimensions(path: &Path) -> Option<(u32, u32, String)> {
    let reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let format = format!("{:?}", reader.format()?).to_uppercase();
    let (w, h) = reader.into_dimensions().ok()?;
    Some((w, h, format))
}

fn decode(path: &Path, cancel: &CancelToken) -> Result<Option<Preview>, String> {
    let open = || -> Result<ImageReader<_>, String> {
        ImageReader::open(path)
            .and_then(ImageReader::with_guessed_format)
            .map_err(|e| e.to_string())
    };
    decode_with(open, cancel)
}

fn decode_with<R: std::io::BufRead + std::io::Seek>(
    open: impl Fn() -> Result<ImageReader<R>, String>,
    cancel: &CancelToken,
) -> Result<Option<Preview>, String> {
    let reader = open()?;
    let format = reader
        .format()
        .map(|f| format!("{f:?}").to_uppercase())
        .unwrap_or_else(|| "Image".to_owned());
    let (width, height) = reader.into_dimensions().map_err(|e| e.to_string())?;
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Ok(Some(Preview::Unavailable(format!(
            "{format} · {width} × {height}: too large to preview"
        ))));
    }
    if cancel.is_cancelled() {
        return Ok(None);
    }
    let mut reader = open()?;
    // The header can lie about the size: cap what decoding may allocate.
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(64_000);
    limits.max_image_height = Some(64_000);
    limits.max_alloc = Some(MAX_PIXELS * 4 + (64 << 20));
    reader.limits(limits);
    let image = reader.decode().map_err(|e| e.to_string())?;
    if cancel.is_cancelled() {
        return Ok(None);
    }
    Ok(Some(Preview::Image(to_preview(
        &image, width, height, format,
    ))))
}

/// Downscales (if needed) and converts to RGBA8.
pub fn to_preview(image: &DynamicImage, width: u32, height: u32, label: String) -> ImagePreview {
    let small = if image.width() > MAX_SIDE || image.height() > MAX_SIDE {
        image.thumbnail(MAX_SIDE, MAX_SIDE)
    } else {
        image.clone()
    };
    let rgba = small.to_rgba8();
    ImagePreview {
        width,
        height,
        label,
        size: [rgba.width() as usize, rgba.height() as usize],
        rgba: Arc::from(rgba.into_raw()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgb};

    #[test]
    fn decodes_and_downscales() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("wide.png");
        ImageBuffer::from_fn(3200, 100, |x, _| Rgb([(x % 256) as u8, 0, 0]))
            .save(&path)
            .unwrap();
        let Some(Preview::Image(img)) = load(&path, &CancelToken::new()) else {
            panic!("expected an image");
        };
        assert_eq!((img.width, img.height), (3200, 100));
        assert_eq!(img.label, "PNG");
        assert_eq!(img.size, [1600, 50]);
        assert_eq!(img.rgba.len(), 1600 * 50 * 4);
    }

    #[test]
    fn broken_images_fail_politely() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("broken.png");
        std::fs::write(&path, b"\x89PNG\r\n\x1a\nnot really").unwrap();
        assert!(matches!(
            load(&path, &CancelToken::new()),
            Some(Preview::Failed(_))
        ));
    }
}
