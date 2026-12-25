//! System file icons as textures. One worker thread asks the system
//! ([`ferrite_core::sys_icon`]); icons are cached by extension (by path for
//! programs and shortcuts). The themed icons are drawn while an icon loads,
//! when the system has none, and when the user turned system icons off.
//! Folders always keep the themed folder icon.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crossbeam_channel::{Receiver, Sender};
use egui::{ColorImage, Context, TextureHandle, TextureId, TextureOptions};
use ferrite_core::sys_icon::{self, Icon};

/// Icons asked for and not back yet, at most (the rest wait a frame).
const MAX_PENDING: usize = 64;
/// Per-file icons kept at most before they are dropped and asked again.
const MAX_FILE_ICONS: usize = 1024;

struct Request {
    key: String,
    path: PathBuf,
    ctx: Context,
}

struct Cache {
    /// `None`: asked and not back yet, or the system has no icon.
    slots: HashMap<String, Option<TextureHandle>>,
    pending: usize,
    files: usize,
    tx: Option<Sender<Request>>,
    rx: Receiver<(String, Option<Icon>)>,
}

thread_local! {
    static ENABLED: Cell<bool> = const { Cell::new(false) };
    static CACHE: RefCell<Cache> = RefCell::new(Cache::start());
}

/// Uses system icons (when the system has them) instead of themed ones.
pub fn set_enabled(on: bool) {
    ENABLED.with(|e| e.set(on && sys_icon::SUPPORTED));
}

pub fn enabled() -> bool {
    ENABLED.with(Cell::get)
}

/// The system icon for the file at `path`, once it has loaded.
pub fn texture(ctx: &Context, path: &Path) -> Option<TextureId> {
    if !enabled() {
        return None;
    }
    CACHE.with(|c| c.borrow_mut().texture(ctx, path))
}

impl Cache {
    fn start() -> Self {
        let (tx, requests) = crossbeam_channel::unbounded::<Request>();
        let (done, rx) = crossbeam_channel::unbounded();
        let spawned = std::thread::Builder::new()
            .name("ferrite-icons".into())
            .spawn(move || {
                for Request { key, path, ctx } in requests {
                    let icon = sys_icon::load(&path);
                    if done.send((key, icon)).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            });
        if let Err(err) = &spawned {
            log::warn!("could not start the icon thread: {err}");
        }
        Self {
            slots: HashMap::new(),
            pending: 0,
            files: 0,
            tx: spawned.ok().map(|_| tx),
            rx,
        }
    }

    fn texture(&mut self, ctx: &Context, path: &Path) -> Option<TextureId> {
        self.receive(ctx);
        let key = sys_icon::cache_key(path);
        if let Some(slot) = self.slots.get(&key) {
            return slot.as_ref().map(TextureHandle::id);
        }
        if self.pending >= MAX_PENDING {
            return None;
        }
        let tx = self.tx.as_ref()?;
        if key.starts_with("file:") {
            if self.files >= MAX_FILE_ICONS {
                self.slots
                    .retain(|k, v| !k.starts_with("file:") || v.is_none());
                self.files = 0;
            }
            self.files += 1;
        }
        let request = Request {
            key: key.clone(),
            path: path.to_path_buf(),
            ctx: ctx.clone(),
        };
        if tx.send(request).is_ok() {
            self.pending += 1;
            self.slots.insert(key, None);
        }
        None
    }

    fn receive(&mut self, ctx: &Context) {
        while let Ok((key, icon)) = self.rx.try_recv() {
            self.pending = self.pending.saturating_sub(1);
            let texture = icon.map(|icon| {
                let size = [icon.width as usize, icon.height as usize];
                let image = ColorImage::from_rgba_unmultiplied(size, &icon.rgba);
                ctx.load_texture(format!("icon:{key}"), image, TextureOptions::LINEAR)
            });
            self.slots.insert(key, texture);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_means_themed_icons() {
        set_enabled(false);
        assert_eq!(texture(&Context::default(), Path::new("a.txt")), None);
    }

    #[cfg(windows)]
    #[test]
    fn icons_load_in_the_background_once_per_extension() {
        set_enabled(true);
        let ctx = Context::default();
        let mut icon = None;
        for _ in 0..300 {
            icon = texture(&ctx, Path::new("Z:/nowhere/a.txt"));
            if icon.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let icon = icon.expect("a system icon for .txt");
        assert_eq!(texture(&ctx, Path::new("Z:/other/b.TXT")), Some(icon));
        set_enabled(false);
    }
}
