//! Talks to the system clipboard on short-lived threads (another program
//! can hold it open for a moment). Copying writes files there too; pasting
//! reads it when something else was copied since, saving a copied image or
//! text as a new file.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crossbeam_channel::{Receiver, Sender, unbounded};
use ferrite_core::sys_clipboard::{self, Content};

#[derive(Debug, PartialEq, Eq)]
pub enum ClipEvent {
    /// Our files are on the clipboard; its change counter is now this.
    Wrote(u32),
    /// Files another program copied: transfer them into `dest`.
    Paste {
        paths: Vec<PathBuf>,
        cut: bool,
        dest: PathBuf,
    },
    /// An image or text was saved as this new file.
    Created(PathBuf),
    /// Nothing usable was on the clipboard.
    Empty,
    Failed(String),
}

/// Where pasted images and text go.
#[derive(Clone, Debug)]
pub struct PasteTarget {
    pub dest: PathBuf,
    pub image: PathBuf,
    pub text: PathBuf,
}

pub struct SysClip {
    tx: Sender<ClipEvent>,
    rx: Receiver<ClipEvent>,
    waker: Arc<dyn Fn() + Send + Sync>,
    /// The clipboard's change counter right after our last copy: while it
    /// still matches, Ferrite's own clipboard is the current one.
    pub ours: Option<u32>,
}

impl SysClip {
    pub fn new(waker: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (tx, rx) = unbounded();
        Self {
            tx,
            rx,
            waker,
            ours: None,
        }
    }

    /// Off in tests (they must not touch the real clipboard) and where the
    /// system has no file clipboard.
    pub fn enabled() -> bool {
        sys_clipboard::AVAILABLE && !cfg!(test)
    }

    /// True when another program copied something after Ferrite did.
    pub fn changed_elsewhere(&self) -> bool {
        Self::enabled() && Some(sys_clipboard::sequence()) != self.ours
    }

    pub fn write(&self, paths: Vec<PathBuf>, cut: bool) {
        if !Self::enabled() {
            return;
        }
        self.spawn(move || match sys_clipboard::write_files(&paths, cut) {
            Ok(()) => ClipEvent::Wrote(sys_clipboard::sequence()),
            Err(e) => ClipEvent::Failed(format!("Could not use the system clipboard: {e}")),
        });
    }

    pub fn paste(&self, target: PasteTarget) {
        self.spawn(move || match sys_clipboard::read() {
            Ok(content) => handle_paste(content, target),
            Err(e) => ClipEvent::Failed(format!("Could not read the clipboard: {e}")),
        });
    }

    pub fn try_recv(&self) -> Option<ClipEvent> {
        self.rx.try_recv().ok()
    }

    fn spawn(&self, job: impl FnOnce() -> ClipEvent + Send + 'static) {
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        let run = move || {
            let _ = tx.send(job());
            waker();
        };
        if let Err(e) = std::thread::Builder::new()
            .name("ferrite-clipboard".into())
            .spawn(run)
        {
            log::warn!("could not start a clipboard thread: {e}");
        }
    }
}

/// Turns what was on the clipboard into a paste or a new file.
pub fn handle_paste(content: Content, target: PasteTarget) -> ClipEvent {
    let saved = match content {
        Content::Files { paths, cut } => {
            return ClipEvent::Paste {
                paths,
                cut,
                dest: target.dest,
            };
        }
        Content::Nothing => return ClipEvent::Empty,
        Content::Image(bmp) => save_image(&bmp, &target.image).map(|()| target.image),
        Content::Text(text) => write_new(&target.text, text.as_bytes()).map(|()| target.text),
    };
    match saved {
        Ok(path) => ClipEvent::Created(path),
        Err(e) => ClipEvent::Failed(format!("Could not save the pasted item: {e}")),
    }
}

/// Saves a `.bmp` file's bytes as a PNG.
fn save_image(bmp: &[u8], path: &Path) -> Result<(), String> {
    let image = image::load_from_memory_with_format(bmp, image::ImageFormat::Bmp)
        .map_err(|e| e.to_string())?;
    let mut png = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut png, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    write_new(path, &png.into_inner())
}

/// Writes a file that must not exist yet (never overwrites).
fn write_new(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| e.to_string())?;
    file.write_all(bytes).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(dir: &Path) -> PasteTarget {
        PasteTarget {
            dest: dir.to_path_buf(),
            image: dir.join("Pasted image.png"),
            text: dir.join("Pasted text.txt"),
        }
    }

    #[test]
    fn pasted_images_and_text_become_files() {
        let tmp = tempfile::tempdir().unwrap();
        // A 2x1 24-bit DIB: blue, red.
        let mut dib = Vec::new();
        for v in [40u32, 2, 1] {
            dib.extend_from_slice(&v.to_le_bytes());
        }
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&24u16.to_le_bytes());
        dib.extend_from_slice(&[0; 24]);
        dib.extend_from_slice(&[255, 0, 0, 0, 0, 255, 0, 0]); // rows pad to 4
        let bmp = sys_clipboard::dib_to_bmp(&dib).unwrap();
        let event = handle_paste(Content::Image(bmp), target(tmp.path()));
        let png = tmp.path().join("Pasted image.png");
        assert_eq!(event, ClipEvent::Created(png.clone()));
        let image = image::open(&png).unwrap().to_rgb8();
        assert_eq!(image.dimensions(), (2, 1));
        assert_eq!(image.get_pixel(0, 0).0, [0, 0, 255]);
        assert_eq!(image.get_pixel(1, 0).0, [255, 0, 0]);

        let event = handle_paste(Content::Text("hello".into()), target(tmp.path()));
        assert!(matches!(event, ClipEvent::Created(_)));
        let text = tmp.path().join("Pasted text.txt");
        assert_eq!(std::fs::read_to_string(&text).unwrap(), "hello");
        // Never overwrites.
        let again = handle_paste(Content::Text("x".into()), target(tmp.path()));
        assert!(matches!(again, ClipEvent::Failed(_)));
        assert_eq!(std::fs::read_to_string(&text).unwrap(), "hello");

        let files = Content::Files {
            paths: vec![PathBuf::from("C:\\a.txt")],
            cut: true,
        };
        assert_eq!(
            handle_paste(files, target(tmp.path())),
            ClipEvent::Paste {
                paths: vec![PathBuf::from("C:\\a.txt")],
                cut: true,
                dest: tmp.path().to_path_buf()
            }
        );
    }
}
