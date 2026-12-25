//! Search (`/`): fuzzy search over the whole index as you type, with filter
//! chips (`ext:pdf size:>1mb modified:<7d`) and a live result count. The
//! index answers on its own thread; this view only sends queries and draws
//! the latest answer. A `content:` filter searches inside the files under
//! the current folder instead, on a worker thread that a new keystroke
//! cancels; hits stream in with their matching line.

use std::path::{Path, PathBuf};
use std::time::Duration;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crossbeam_channel::Receiver;
use egui::{Align2, Context, Id, Rect, ScrollArea, Sense, Ui, pos2, vec2};
use ferrite_core::format::{format_count, format_size, group_thousands};
use ferrite_index::content::{self, ContentHit, Scanned};
use ferrite_index::filter::Query;
use ferrite_index::service::{Found, IndexHandle};

use crate::explorer::scroll_into_view;
use crate::finder::{self, Nav};
use crate::{popup, theme};

/// Results asked for per query.
pub const LIMIT: usize = 200;
const ROW_HEIGHT: f32 = 46.0;
const VISIBLE_ROWS: f32 = 9.0;

pub enum Outcome {
    Open,
    Close,
    Reveal(PathBuf),
}

/// Index state shown in the popup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IndexStatus {
    pub records: usize,
    pub done: bool,
}

#[derive(Default)]
pub struct SearchView {
    pub query: String,
    sent: Option<String>,
    waiting: Option<u64>,
    pub results: Vec<Found>,
    pub total: usize,
    elapsed: Duration,
    selected: usize,
    opened_at: Option<f64>,
    scroll_to_selected: bool,
    scroll_offset: f32,
    /// For `tag:` filters.
    pub tags: std::sync::Arc<ferrite_core::tags::Tags>,
    /// Where `content:` searches look (the current folder).
    pub root: Option<PathBuf>,
    /// The running content search.
    job: Option<ContentJob>,
    /// Matching line (number, text) per result, for content searches.
    pub(crate) lines: Vec<(usize, String)>,
    /// The last content search finished (with how much it read).
    scanned: Option<Scanned>,
    ctx: Option<Context>,
}

enum ContentMsg {
    Hit(ContentHit),
    Done(Scanned),
}

struct ContentJob {
    cancel: Arc<AtomicBool>,
    rx: Receiver<ContentMsg>,
}

impl Drop for ContentJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl SearchView {
    /// Takes a search response if it answers the latest query.
    pub fn receive(&mut self, id: u64, hits: Vec<Found>, total: usize, elapsed: Duration) {
        if self.waiting != Some(id) {
            return;
        }
        self.waiting = None;
        self.results = hits;
        self.total = total;
        self.elapsed = elapsed;
        self.selected = self.selected.min(self.results.len().saturating_sub(1));
    }

    /// Sends the query to the index if it changed (or the index grew).
    pub fn refresh(&mut self, index: &mut IndexHandle, force: bool) {
        let content = Query::parse(&self.query).content.is_some();
        let same = self.sent.as_deref() == Some(self.query.as_str());
        if same && (!force || content) {
            return;
        }
        self.sent = Some(self.query.clone());
        self.job = None; // cancels a running content search
        self.lines.clear();
        self.scanned = None;
        let query = Query::parse(&self.query);
        if query.content.is_some() {
            self.start_content(query);
            return;
        }
        if query.is_empty() {
            self.waiting = None;
            self.results.clear();
            self.total = 0;
            return;
        }
        let only = (!query.tags.is_empty()).then(|| {
            std::sync::Arc::new(
                query
                    .tags
                    .iter()
                    .flat_map(|t| self.tags.with_tag(t))
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect(),
            )
        });
        self.waiting = Some(index.search_within(&self.query, LIMIT, only));
    }

    /// Starts reading files under `root` for `query.content`.
    fn start_content(&mut self, query: Query) {
        self.waiting = None;
        self.results.clear();
        self.total = 0;
        let Some(root) = self.root.clone() else {
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = crossbeam_channel::unbounded();
        let ctx = self.ctx.clone();
        let stop = Arc::clone(&cancel);
        let started = std::time::Instant::now();
        let spawned = std::thread::Builder::new()
            .name("ferrite-content".into())
            .spawn(move || {
                ferrite_core::priority::lower_current_thread();
                let wake = || {
                    if let Some(ctx) = &ctx {
                        ctx.request_repaint();
                    }
                };
                let send = |msg| {
                    let _ = tx.send(msg);
                    wake();
                };
                let now = ferrite_index::service::now_secs();
                let cancelled = || stop.load(Ordering::Relaxed);
                let scanned = ferrite_index::pool::for_path(&root).install(|| {
                    content::search(&root, &query, now, LIMIT, &cancelled, &|hit| {
                        send(ContentMsg::Hit(hit));
                    })
                });
                if !cancelled() {
                    log::debug!("content search: {scanned:?} in {:?}", started.elapsed());
                    send(ContentMsg::Done(scanned));
                }
            });
        if spawned.is_ok() {
            self.job = Some(ContentJob { cancel, rx });
        }
    }

    /// Takes the content hits found since the last frame.
    pub(crate) fn drain_content(&mut self) {
        let Some(job) = &self.job else { return };
        let mut done = None;
        for msg in job.rx.try_iter() {
            match msg {
                ContentMsg::Hit(hit) => {
                    let name = hit
                        .path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let parent = hit
                        .path
                        .parent()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    self.results.push(Found {
                        path: hit.path,
                        name,
                        parent,
                        is_dir: false,
                        size: hit.size,
                        modified: hit.modified,
                        matched: Vec::new(),
                    });
                    self.lines.push((hit.line, hit.text));
                }
                ContentMsg::Done(scanned) => done = Some(scanned),
            }
        }
        self.total = self.results.len();
        if let Some(scanned) = done {
            self.scanned = Some(scanned);
            self.job = None;
        }
    }

    /// A content search is still reading files.
    pub fn content_running(&self) -> bool {
        self.job.is_some()
    }

    pub fn ui(
        &mut self,
        ctx: &Context,
        screen: Rect,
        index: &mut IndexHandle,
        status: IndexStatus,
        home: Option<&Path>,
    ) -> Outcome {
        if self.ctx.is_none() {
            self.ctx = Some(ctx.clone());
        }
        self.drain_content();
        let opened_at = *self.opened_at.get_or_insert_with(|| ctx.input(|i| i.time));
        let nav = Nav::read(ctx);
        if nav.close {
            return Outcome::Close;
        }
        if nav.accept {
            return match self.results.get(self.selected) {
                Some(found) => Outcome::Reveal(found.path.clone()),
                None => Outcome::Open,
            };
        }
        if nav.delta != 0 && !self.results.is_empty() {
            self.selected = nav.moved(self.selected, self.results.len());
            self.scroll_to_selected = true;
        }

        let width = (theme::PALETTE_WIDTH + 120.0).min(screen.width() - 40.0);
        let top = pos2(screen.center().x, screen.top() + screen.height() * 0.12);
        let id = Id::new("ferrite_search");
        let mut clicked = None;
        popup::show(ctx, id, top, width, opened_at, |ui| {
            if finder::query_box(
                ui,
                id.with("query"),
                &mut self.query,
                "Search files…  ext:pdf  size:>1mb  modified:<7d  tag:review  content:\"text\"",
            ) {
                self.selected = 0;
            }
            self.header(ui, status);
            finder::divider(ui);
            clicked = self.list(ui, home);
        });
        self.refresh(index, false);
        match clicked {
            Some(path) => Outcome::Reveal(path),
            None => Outcome::Open,
        }
    }

    /// Chips on the left, count and timing on the right.
    fn header(&self, ui: &mut Ui, status: IndexStatus) {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
        let painter = ui.painter();
        let mut x = rect.left() + 10.0;
        for chip in Query::parse(&self.query).chips() {
            x = finder::chip(painter, x, rect.center().y, &chip) + 6.0;
        }
        let content = Query::parse(&self.query).content.is_some();
        let count = if self.query.trim().is_empty() {
            String::new()
        } else if content {
            let files = format_count(self.total, "file contains it", "files contain it");
            match self.scanned {
                None if self.job.is_some() => format!("reading files…  {files}"),
                Some(s) if s.truncated => {
                    format!("first {files}  ·  {} read", group_thousands(s.files))
                }
                Some(s) => format!("{files}  ·  {} read", group_thousands(s.files)),
                None => files,
            }
        } else {
            let mut text = format_count(self.total, "result", "results");
            if cfg!(debug_assertions) || self.elapsed > Duration::from_millis(16) {
                text.push_str(&format!(
                    "  ·  {:.1} ms",
                    self.elapsed.as_secs_f64() * 1000.0
                ));
            }
            text
        };
        let indexing = if status.done || content {
            String::new()
        } else {
            format!("indexing… {}   ", group_thousands(status.records))
        };
        painter.text(
            pos2(rect.right() - 10.0, rect.center().y),
            Align2::RIGHT_CENTER,
            format!("{indexing}{count}"),
            theme::mono_font(theme::STATUS_FONT_SIZE - 1.0),
            theme::text_dim(),
        );
    }

    /// Result rows; returns the clicked path.
    fn list(&mut self, ui: &mut Ui, home: Option<&Path>) -> Option<PathBuf> {
        if self.results.is_empty() {
            let text = if self.query.trim().is_empty() {
                "Type to search every indexed file and folder"
            } else if self.waiting.is_some() || self.job.is_some() {
                "Searching…"
            } else {
                "No matches"
            };
            ui.add_space(6.0);
            ui.label(egui::RichText::new(format!("  {text}")).color(theme::text_dim()));
            ui.add_space(10.0);
            return None;
        }
        let mut clicked = None;
        let mut area = ScrollArea::vertical()
            .max_height(ROW_HEIGHT * VISIBLE_ROWS)
            // Sized from this frame's rows, not last frame's content.
            .min_scrolled_height(ROW_HEIGHT * (self.results.len() as f32).min(VISIBLE_ROWS))
            .auto_shrink([false, true]);
        if std::mem::take(&mut self.scroll_to_selected)
            && let Some(offset) = scroll_into_view(
                self.selected,
                ROW_HEIGHT,
                self.scroll_offset,
                ROW_HEIGHT * VISIBLE_ROWS,
            )
        {
            area = area.vertical_scroll_offset(offset);
        }
        let output = area.show_rows(ui, ROW_HEIGHT, self.results.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for i in range {
                let found = &self.results[i];
                let (rect, response) =
                    ui.allocate_exact_size(vec2(ui.available_width(), ROW_HEIGHT), Sense::click());
                paint_row(
                    ui,
                    rect,
                    found,
                    self.lines.get(i),
                    i == self.selected,
                    response.hovered(),
                    home,
                );
                if response.clicked() {
                    clicked = Some(found.path.clone());
                }
            }
        });
        self.scroll_offset = output.state.offset.y;
        clicked
    }
}

fn paint_row(
    ui: &Ui,
    rect: Rect,
    found: &Found,
    line: Option<&(usize, String)>,
    selected: bool,
    hovered: bool,
    home: Option<&Path>,
) {
    let painter = ui.painter();
    let pill = rect.shrink2(vec2(4.0, 2.0));
    if selected {
        painter.rect_filled(pill, theme::CHIP_RADIUS, theme::selection());
    } else if hovered {
        painter.rect_filled(pill, theme::CHIP_RADIUS, theme::hover_fill());
    }
    finder::icon(painter, rect.left() + 16.0, rect.center().y, found.is_dir);
    let text_left = rect.left() + 16.0 + theme::ROW_ICON_SIZE + 12.0;
    let detail = if found.is_dir {
        String::new()
    } else {
        format_size(found.size)
    };
    let detail_w = 90.0;
    let max_w = rect.right() - text_left - detail_w - 14.0;
    let name = painter.layout_job(finder::highlighted(
        &found.name,
        &found.matched,
        theme::ui_font(theme::ROW_FONT_SIZE),
        max_w,
        selected,
    ));
    painter.galley(pos2(text_left, rect.top() + 5.0), name, theme::text());
    let below = match line {
        Some((n, text)) => format!("{n}: {text}"),
        None => finder::tilde(&found.parent, home),
    };
    let parent = painter.layout_job(finder::dim_line(
        &below,
        theme::mono_font(theme::STATUS_FONT_SIZE - 1.5),
        max_w,
    ));
    painter.galley(
        pos2(text_left, rect.bottom() - 19.0),
        parent,
        theme::text_dim(),
    );
    painter.text(
        pos2(rect.right() - 14.0, rect.center().y),
        Align2::RIGHT_CENTER,
        detail,
        theme::mono_font(theme::STATUS_FONT_SIZE - 1.0),
        theme::text_dim(),
    );
}
