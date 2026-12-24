//! "Checksum…": hashes the selected files on a worker thread and shows the
//! results in a popup. 1/2/3 switch between SHA-256, BLAKE3 and MD5, C (or
//! Ctrl+C) copies `hash  name` lines, Ctrl+V compares with a pasted hash.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crossbeam_channel::Receiver;
use egui::{Context, Event, Id, Key, Modifiers, Rect, RichText, ScrollArea, pos2};
use ferrite_core::checksum::{self, Algo};
use ferrite_core::format::format_size;

use crate::{finder, popup, theme};

pub enum Outcome {
    Open,
    Close,
}

enum Msg {
    Start {
        index: usize,
        size: u64,
    },
    Done {
        index: usize,
        result: Result<String, String>,
    },
}

struct Row {
    name: String,
    size: Option<u64>,
    result: Option<Result<String, String>>,
}

pub struct ChecksumView {
    files: Vec<PathBuf>,
    pub algo: Algo,
    rows: Vec<Row>,
    /// Bytes read of the file being hashed.
    read: Arc<AtomicU64>,
    current: Option<usize>,
    cancel: Arc<AtomicBool>,
    rx: Receiver<Msg>,
    /// A pasted hash to compare against.
    pub compare: Option<String>,
    copied: bool,
    opened_at: Option<f64>,
}

impl ChecksumView {
    pub fn new(files: Vec<PathBuf>, algo: Algo) -> Self {
        let (cancel, read) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicU64::new(0)),
        );
        let (_, rx) = crossbeam_channel::unbounded();
        let mut view = Self {
            files,
            algo,
            rows: Vec::new(),
            read,
            current: None,
            cancel,
            rx,
            compare: None,
            copied: false,
            opened_at: None,
        };
        view.start(algo);
        view
    }

    /// (Re)starts hashing every file with `algo`.
    fn start(&mut self, algo: Algo) {
        self.cancel.store(true, Ordering::Relaxed);
        self.algo = algo;
        self.cancel = Arc::new(AtomicBool::new(false));
        self.read = Arc::new(AtomicU64::new(0));
        self.current = None;
        self.copied = false;
        self.rows = self
            .files
            .iter()
            .map(|p| Row {
                name: p.file_name().map_or_else(
                    || p.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                ),
                size: None,
                result: None,
            })
            .collect();
        let (tx, rx) = crossbeam_channel::unbounded();
        self.rx = rx;
        let (files, cancel, read) = (self.files.clone(), self.cancel.clone(), self.read.clone());
        let spawned = std::thread::Builder::new()
            .name("ferrite-checksum".into())
            .spawn(move || {
                for (index, path) in files.iter().enumerate() {
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let size = std::fs::metadata(path).map_or(0, |m| m.len());
                    read.store(0, Ordering::Relaxed);
                    let _ = tx.send(Msg::Start { index, size });
                    let stop = || cancel.load(Ordering::Relaxed);
                    let result = match checksum::hash_file(path, algo, &stop, &mut |n| {
                        read.store(n, Ordering::Relaxed)
                    }) {
                        Ok(Some(hash)) => Ok(hash),
                        Ok(None) => return,
                        Err(e) => Err(e.to_string()),
                    };
                    let _ = tx.send(Msg::Done { index, result });
                }
            });
        if let Err(err) = spawned {
            for row in &mut self.rows {
                row.result = Some(Err(err.to_string()));
            }
        }
    }

    fn pump(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Start { index, size } => {
                    self.rows[index].size = Some(size);
                    self.current = Some(index);
                }
                Msg::Done { index, result } => {
                    self.rows[index].result = Some(result);
                    if self.current == Some(index) {
                        self.current = None;
                    }
                }
            }
        }
    }

    pub fn finished(&self) -> bool {
        self.rows.iter().all(|r| r.result.is_some())
    }

    /// The hashes so far, one result per file (`None` while running).
    pub fn hashes(&mut self) -> Vec<Option<Result<String, String>>> {
        self.pump();
        self.rows.iter().map(|r| r.result.clone()).collect()
    }

    /// `hash  name` lines, as `sha256sum` writes them.
    pub fn listing(&self) -> String {
        self.rows
            .iter()
            .filter_map(|r| match &r.result {
                Some(Ok(hash)) => Some(format!("{hash}  {}\n", r.name)),
                _ => None,
            })
            .collect()
    }

    /// Indices of files whose hash equals the pasted one.
    pub fn matches(&self) -> Vec<usize> {
        let Some(want) = &self.compare else {
            return Vec::new();
        };
        (0..self.rows.len())
            .filter(|i| matches!(&self.rows[*i].result, Some(Ok(h)) if h == want))
            .collect()
    }

    pub fn ui(&mut self, ctx: &Context, screen: Rect) -> Outcome {
        self.pump();
        let opened_at = *self.opened_at.get_or_insert_with(|| ctx.input(|i| i.time));
        let mut copy = false;
        let mut pasted = None;
        let mut algo = None;
        let esc = ctx.input_mut(|i| {
            for (key, a) in [
                (Key::Num1, Algo::Sha256),
                (Key::Num2, Algo::Blake3),
                (Key::Num3, Algo::Md5),
            ] {
                if i.consume_key(Modifiers::NONE, key) {
                    algo = Some(a);
                }
            }
            copy |= i.consume_key(Modifiers::NONE, Key::C);
            i.events.retain(|e| match e {
                Event::Copy => {
                    copy = true;
                    false
                }
                Event::Paste(text) => {
                    pasted = Some(text.clone());
                    false
                }
                Event::Text(_) => false,
                _ => true,
            });
            i.consume_key(Modifiers::NONE, Key::Escape)
        });
        if esc {
            self.cancel.store(true, Ordering::Relaxed);
            return Outcome::Close;
        }
        if let Some(a) = algo.filter(|a| *a != self.algo) {
            self.start(a);
        }
        if let Some(text) = pasted {
            self.compare = Some(checksum::parse_pasted(&text).unwrap_or_default());
        }
        if copy && !self.listing().is_empty() {
            ctx.copy_text(self.listing());
            self.copied = true;
        }
        if !self.finished() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }

        let width = (theme::PALETTE_WIDTH * 1.25).min(screen.width() - 40.0);
        let top = pos2(screen.center().x, screen.top() + screen.height() * 0.16);
        let id = Id::new("ferrite_checksum");
        let matches = self.matches();
        popup::show(ctx, id, top, width, opened_at, |ui| {
            ui.add_space(8.0);
            let tabs: Vec<String> = Algo::ALL
                .iter()
                .enumerate()
                .map(|(i, a)| {
                    if *a == self.algo {
                        format!("[{} {}]", i + 1, a.name())
                    } else {
                        format!(" {} {} ", i + 1, a.name())
                    }
                })
                .collect();
            ui.label(
                RichText::new(format!("  Checksums   {}", tabs.join("  ")))
                    .font(theme::mono_font(theme::STATUS_FONT_SIZE))
                    .color(theme::text()),
            );
            finder::divider(ui);
            ui.add_space(6.0);
            ScrollArea::vertical()
                .max_height(theme::PALETTE_ROW_HEIGHT * 9.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for (i, row) in self.rows.iter().enumerate() {
                        self.row_ui(ui, i, row, matches.contains(&i));
                    }
                });
            finder::divider(ui);
            ui.add_space(6.0);
            let (status, color) = self.footer(&matches);
            ui.label(
                RichText::new(status)
                    .font(theme::mono_font(theme::STATUS_FONT_SIZE))
                    .color(color),
            );
            ui.add_space(4.0);
        });
        Outcome::Open
    }

    fn row_ui(&self, ui: &mut egui::Ui, index: usize, row: &Row, matched: bool) {
        let name = if matched {
            format!("  {}   \u{2713} matches", row.name)
        } else {
            format!("  {}", row.name)
        };
        let color = if matched {
            theme::success()
        } else {
            theme::text()
        };
        ui.label(
            RichText::new(name)
                .font(theme::ui_font(theme::ROW_FONT_SIZE))
                .color(color),
        );
        let (text, color) = match &row.result {
            Some(Ok(hash)) => (hash.clone(), theme::text_dim()),
            Some(Err(e)) => (e.clone(), theme::peach()),
            None if self.current == Some(index) => {
                let size = row.size.unwrap_or(0);
                let read = self.read.load(Ordering::Relaxed).min(size);
                let pct = (read * 100).checked_div(size).unwrap_or(0);
                (
                    format!("hashing\u{2026} {pct}% of {}", format_size(size)),
                    theme::text_dim(),
                )
            }
            None => ("waiting\u{2026}".to_owned(), theme::text_dim()),
        };
        ui.label(
            RichText::new(format!("  {text}"))
                .font(theme::mono_font(theme::STATUS_FONT_SIZE))
                .color(color),
        );
        ui.add_space(6.0);
    }

    fn footer(&self, matches: &[usize]) -> (String, egui::Color32) {
        match &self.compare {
            Some(want) if want.is_empty() => {
                ("The clipboard holds no hash".to_owned(), theme::peach())
            }
            Some(_) if !matches.is_empty() => (
                format!("The pasted hash matches {}", self.rows[matches[0]].name),
                theme::success(),
            ),
            Some(_) if self.finished() => {
                ("No file matches the pasted hash".to_owned(), theme::peach())
            }
            _ if self.copied => ("Copied".to_owned(), theme::success()),
            _ => (
                "1/2/3 algorithm \u{b7} C copy \u{b7} Ctrl+V compare with the clipboard \u{b7} Esc close"
                    .to_owned(),
                theme::text_dim(),
            ),
        }
    }
}

impl Drop for ChecksumView {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}
