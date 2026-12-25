//! Thumbnails for the grid view. Videos and documents get the system's
//! thumbnail (Windows). Images are decoded and downscaled in their
//! own lane (never on the UI thread), kept on disk so the next visit is
//! quick, and held as textures for the cells on screen.
//!
//! Each frame the grid asks [`Thumbs::get`] for the cells it draws; jobs for
//! cells that scrolled away are cancelled at [`Thumbs::end_frame`], and the
//! oldest textures are dropped once there are more than [`MAX_TEXTURES`].

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::{Duration, SystemTime};

use crossbeam_channel::{Receiver, Sender};
use egui::{ColorImage, Context, TextureHandle, TextureOptions};
use ferrite_core::jobs::CancelToken;
use ferrite_core::lanes::Lane;
use ferrite_core::sys_icon;
use image::ImageReader;

/// Longest side of a thumbnail, in pixels.
pub const SIDE: u32 = 192;
/// Textures kept at most (about 150 KB each).
pub const MAX_TEXTURES: usize = 240;
/// Images with more pixels than this are not decoded (memory).
const MAX_PIXELS: u64 = 120_000_000;
/// Source files smaller than this are decoded again rather than cached.
const CACHE_MIN_BYTES: u64 = 96 * 1024;

/// Two decoders: thumbnails must never crowd out listings and previews.
static LANE: LazyLock<Lane> = LazyLock::new(|| Lane::new("thumb", 2, 6, Duration::from_secs(5)));
static CACHE_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Keeps decoded thumbnails in `dir` (set once at startup).
pub fn set_cache_dir(dir: PathBuf) {
    let _ = CACHE_DIR.set(dir);
}

/// Whether the grid shows a thumbnail for this file name.
pub fn is_thumbnailable(name: &str) -> bool {
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "ico" | "tif" | "tiff" | "webp" | "tga" | "qoi"
    ) || sys_icon::has_system_thumbnail(name)
}

enum Slot {
    Pending(CancelToken),
    Ready(TextureHandle),
    Failed,
}

struct Done {
    path: PathBuf,
    image: Option<ColorImage>,
}

pub struct Thumbs {
    tx: Sender<Done>,
    rx: Receiver<Done>,
    waker: Arc<dyn Fn() + Send + Sync>,
    slots: HashMap<PathBuf, (Slot, u64)>,
    /// Paths asked for this frame.
    wanted: HashSet<PathBuf>,
    frame: u64,
}

impl Thumbs {
    pub fn new(waker: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (tx, rx) = crossbeam_channel::unbounded();
        Self {
            tx,
            rx,
            waker,
            slots: HashMap::new(),
            wanted: HashSet::new(),
            frame: 0,
        }
    }

    /// The texture for `path`, starting its decode if needed.
    pub fn get(
        &mut self,
        ctx: &Context,
        path: &Path,
        modified: Option<SystemTime>,
        size: u64,
    ) -> Option<&TextureHandle> {
        self.receive(ctx);
        self.wanted.insert(path.to_path_buf());
        let frame = self.frame;
        if !self.slots.contains_key(path) {
            let token = CancelToken::new();
            let job = Job {
                path: path.to_path_buf(),
                key: cache_key(path, modified, size),
                size,
                cache: CACHE_DIR.get().cloned(),
                token: token.clone(),
                tx: self.tx.clone(),
                waker: Arc::clone(&self.waker),
            };
            LANE.submit(token.clone(), move || job.run());
            self.slots
                .insert(path.to_path_buf(), (Slot::Pending(token), frame));
        }
        let (slot, used) = self.slots.get_mut(path)?;
        *used = frame;
        match slot {
            Slot::Ready(texture) => Some(texture),
            _ => None,
        }
    }

    /// Cancels decodes nobody looked at this frame and drops old textures.
    pub fn end_frame(&mut self) {
        let wanted = std::mem::take(&mut self.wanted);
        self.slots.retain(|path, (slot, _)| match slot {
            Slot::Pending(token) if !wanted.contains(path) => {
                token.cancel();
                false
            }
            _ => true,
        });
        if self.slots.len() > MAX_TEXTURES {
            let mut ages: Vec<u64> = self.slots.values().map(|(_, used)| *used).collect();
            ages.sort_unstable();
            let cutoff = ages[self.slots.len() - MAX_TEXTURES];
            self.slots
                .retain(|path, (_, used)| *used >= cutoff || wanted.contains(path));
        }
        self.frame += 1;
    }

    /// Forgets everything (a folder was changed on disk, say).
    pub fn clear(&mut self) {
        for (slot, _) in self.slots.values() {
            if let Slot::Pending(token) = slot {
                token.cancel();
            }
        }
        self.slots.clear();
    }

    /// Decodes still running or queued.
    pub fn pending(&self) -> usize {
        self.slots
            .values()
            .filter(|(s, _)| matches!(s, Slot::Pending(_)))
            .count()
    }

    fn receive(&mut self, ctx: &Context) {
        while let Ok(done) = self.rx.try_recv() {
            let Some((slot, _)) = self.slots.get_mut(&done.path) else {
                continue;
            };
            if !matches!(slot, Slot::Pending(_)) {
                continue;
            }
            *slot = match done.image {
                Some(image) => Slot::Ready(ctx.load_texture(
                    format!("thumb:{}", done.path.display()),
                    image,
                    TextureOptions::LINEAR,
                )),
                None => Slot::Failed,
            };
        }
    }
}

/// The cache file name: the path, modification time and size, hashed.
fn cache_key(path: &Path, modified: Option<SystemTime>, size: u64) -> String {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut hasher);
    modified.hash(&mut hasher);
    size.hash(&mut hasher);
    SIDE.hash(&mut hasher);
    format!("{:016x}.png", hasher.finish())
}

struct Job {
    path: PathBuf,
    key: String,
    size: u64,
    cache: Option<PathBuf>,
    token: CancelToken,
    tx: Sender<Done>,
    waker: Arc<dyn Fn() + Send + Sync>,
}

impl Job {
    fn run(self) {
        if self.token.is_cancelled() {
            return;
        }
        let image = self.load();
        if self.token.is_cancelled() {
            return;
        }
        let _ = self.tx.send(Done {
            path: self.path,
            image: image.map(|rgba| {
                let size = [rgba.width() as usize, rgba.height() as usize];
                ColorImage::from_rgba_unmultiplied(size, rgba.as_raw())
            }),
        });
        (self.waker)();
    }

    fn load(&self) -> Option<image::RgbaImage> {
        let cached = self.cache.as_ref().map(|dir| dir.join(&self.key));
        if let Some(file) = &cached
            && let Ok(image) = image::open(file)
        {
            return Some(image.to_rgba8());
        }
        // Making a thumbnail reads the file, which would download it.
        if ferrite_core::cloud::is_online_only(&self.path) {
            return None;
        }
        let name = self.path.file_name()?.to_string_lossy();
        let thumb = if sys_icon::has_system_thumbnail(&name) {
            let t = sys_icon::thumbnail(&self.path, SIDE)?;
            image::RgbaImage::from_raw(t.width, t.height, t.rgba)?
        } else {
            decode(&self.path, &self.token)?
        };
        if self.size >= CACHE_MIN_BYTES
            && let Some(file) = &cached
        {
            let mut bytes = Vec::new();
            let encoded = image::DynamicImage::ImageRgba8(thumb.clone()).write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            );
            if encoded.is_ok()
                && let Err(err) = ferrite_core::config::write_atomic(file, &bytes)
            {
                log::debug!("could not cache a thumbnail: {err}");
            }
        }
        Some(thumb)
    }
}

/// Decodes `path` and shrinks it to fit in `SIDE` × `SIDE`.
pub fn decode(path: &Path, token: &CancelToken) -> Option<image::RgbaImage> {
    let reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let (width, height) = reader.into_dimensions().ok()?;
    if u64::from(width) * u64::from(height) > MAX_PIXELS || token.is_cancelled() {
        return None;
    }
    let mut reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_PIXELS * 4 + (64 << 20));
    reader.limits(limits);
    let image = reader.decode().ok()?;
    if token.is_cancelled() {
        return None;
    }
    Some(image.thumbnail(SIDE, SIDE).to_rgba8())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgb};

    fn wait_for(thumbs: &mut Thumbs, ctx: &Context, path: &Path) -> bool {
        for _ in 0..200 {
            if thumbs.get(ctx, path, None, 200_000).is_some() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn thumbnails_are_small_and_cached_on_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("big.png");
        ImageBuffer::from_fn(1200, 600, |x, _| Rgb([(x % 256) as u8, 0, 0]))
            .save(&path)
            .unwrap();
        let thumb = decode(&path, &CancelToken::new()).unwrap();
        assert_eq!((thumb.width(), thumb.height()), (SIDE, SIDE / 2));

        let cache = tmp.path().join("cache");
        let (tx, rx) = crossbeam_channel::unbounded();
        let job = Job {
            path: path.clone(),
            key: cache_key(&path, None, 200_000),
            size: 200_000,
            cache: Some(cache.clone()),
            token: CancelToken::new(),
            tx,
            waker: Arc::new(|| {}),
        };
        job.run();
        assert!(rx.try_recv().unwrap().image.is_some());
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 1);
    }

    #[test]
    fn scrolled_away_jobs_are_cancelled_and_textures_arrive() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("a.png");
        ImageBuffer::from_fn(40, 30, |_, _| Rgb([9u8, 9, 9]))
            .save(&path)
            .unwrap();
        let ctx = Context::default();
        let mut thumbs = Thumbs::new(Arc::new(|| {}));
        assert!(wait_for(&mut thumbs, &ctx, &path));

        let missing = tmp.path().join("gone.png");
        thumbs.get(&ctx, &missing, None, 0);
        thumbs.end_frame();
        thumbs.end_frame();
        assert_eq!(thumbs.pending(), 0, "nobody asked for it: cancelled");
        assert!(is_thumbnailable("Photo.JPG") && !is_thumbnailable("notes.txt"));
    }
}
