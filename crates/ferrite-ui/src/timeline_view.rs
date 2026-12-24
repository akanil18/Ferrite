//! Timeline tab: recently modified files from every indexed folder, grouped
//! into Today / Yesterday / This week. The same list shows the largest
//! files under a folder (`Shift+L`).

use std::path::{Path, PathBuf};

use egui::{Align2, Rect, ScrollArea, Sense, Ui, UiBuilder, pos2, vec2};
use ferrite_core::format::{format_count, format_size};
use ferrite_core::time::{Period, period, short_time};
use ferrite_index::service::{Found, IndexHandle};

use crate::explorer::scroll_into_view;
use crate::finder;
use crate::theme;

const ROW_HEIGHT: f32 = 46.0;
/// Files asked for; the newest win.
const LIMIT: usize = 3000;
/// Files in the largest-files list.
pub const LARGEST: usize = 1000;

/// What the list shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Recent,
    /// The biggest files under `dir`, filtered by `query`.
    Largest {
        dir: PathBuf,
        query: String,
        /// The folder is outside the index and was walked.
        walked: bool,
    },
}

/// One line of the list: a group header or a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    Header(Period, usize),
    File(usize),
}

/// Group headers interleaved with files, which must be newest first.
pub fn lines(files: &[Found], today_start: i64) -> Vec<Line> {
    let mut out = Vec::new();
    let mut current = None;
    for (i, f) in files.iter().enumerate() {
        let Some(p) = period(f.modified, today_start) else {
            continue;
        };
        if current != Some(p) {
            current = Some(p);
            let count = files[i..]
                .iter()
                .take_while(|g| period(g.modified, today_start) == Some(p))
                .count();
            out.push(Line::Header(p, count));
        }
        out.push(Line::File(i));
    }
    out
}

#[derive(Default)]
pub struct TimelineView {
    pub files: Vec<Found>,
    lines: Vec<Line>,
    waiting: Option<u64>,
    today_start: i64,
    /// Index into `lines`, always a file line when there is one.
    selected: usize,
    scroll_to_selected: bool,
    scroll_offset: f32,
    pub loaded: bool,
    pub mode: Mode,
}

impl TimelineView {
    /// The largest files under `dir`.
    pub fn largest(dir: PathBuf) -> Self {
        Self {
            mode: Mode::Largest {
                dir,
                query: String::new(),
                walked: false,
            },
            ..Self::default()
        }
    }

    /// The tab's title.
    pub fn title(&self) -> &'static str {
        match self.mode {
            Mode::Recent => "Timeline",
            Mode::Largest { .. } => "Largest files",
        }
    }

    /// Asks the index for this week's files, or the largest ones.
    pub fn request(&mut self, index: &mut IndexHandle, today_start: i64) {
        self.today_start = today_start;
        self.waiting = Some(match &self.mode {
            Mode::Recent => index.recent(today_start - 6 * 24 * 3600, LIMIT),
            Mode::Largest { dir, query, .. } => index.largest(dir, query, LARGEST, None),
        });
    }

    /// The filter of the largest-files list (text and chips such as
    /// `ext:mp4`); ask again with [`Self::request`].
    pub fn set_query(&mut self, text: &str) {
        if let Mode::Largest { query, .. } = &mut self.mode {
            *query = text.trim().to_owned();
        }
    }

    pub fn query(&self) -> Option<&str> {
        match &self.mode {
            Mode::Largest { query, .. } => Some(query),
            Mode::Recent => None,
        }
    }

    /// The largest files arrived.
    pub fn receive_largest(&mut self, id: u64, files: Vec<Found>, walked: bool) {
        if let Mode::Largest { walked: w, .. } = &mut self.mode {
            *w = walked;
        }
        self.receive(id, files);
    }

    /// Drops `path` from the list (it was trashed).
    pub fn remove(&mut self, path: &Path) {
        let keep = self.selected;
        self.files.retain(|f| f.path != path);
        self.lines = self.make_lines();
        self.selected = keep.min(self.lines.len().saturating_sub(1));
    }

    fn make_lines(&self) -> Vec<Line> {
        match self.mode {
            Mode::Recent => lines(&self.files, self.today_start),
            Mode::Largest { .. } => (0..self.files.len()).map(Line::File).collect(),
        }
    }

    pub fn receive(&mut self, id: u64, files: Vec<Found>) {
        if self.waiting != Some(id) {
            return;
        }
        let keep = self.selected_path();
        self.waiting = None;
        self.loaded = true;
        self.files = files;
        self.lines = self.make_lines();
        self.selected = keep
            .and_then(|p| {
                self.lines
                    .iter()
                    .position(|l| matches!(l, Line::File(i) if self.files[*i].path == p))
            })
            .or_else(|| self.first_file())
            .unwrap_or(0);
    }

    fn first_file(&self) -> Option<usize> {
        self.lines.iter().position(|l| matches!(l, Line::File(_)))
    }

    pub fn selected_path(&self) -> Option<PathBuf> {
        match self.lines.get(self.selected) {
            Some(Line::File(i)) => Some(self.files[*i].path.clone()),
            _ => None,
        }
    }

    /// Moves by `delta` files, skipping headers, clamped.
    pub fn move_by(&mut self, delta: isize) {
        let files: Vec<usize> = (0..self.lines.len())
            .filter(|&l| matches!(self.lines[l], Line::File(_)))
            .collect();
        let Some(pos) = files
            .iter()
            .position(|&l| l == self.selected)
            .or((!files.is_empty()).then_some(0))
        else {
            return;
        };
        let next = (pos as isize)
            .saturating_add(delta)
            .clamp(0, files.len() as isize - 1);
        self.selected = files[next as usize];
        self.scroll_to_selected = true;
    }

    pub fn status(&self) -> String {
        if let Mode::Largest { dir, query, walked } = &self.mode {
            if !self.loaded {
                return format!("Finding the largest files in {}…", dir.display());
            }
            let total: u64 = self.files.iter().map(|f| f.size).sum();
            let filter = if query.is_empty() {
                String::new()
            } else {
                format!(" matching {query}")
            };
            let source = if *walked {
                " (walked: not indexed)"
            } else {
                ""
            };
            return format!(
                "{}{filter} · {}{source}   ·   Enter reveals · Del trashes · Ctrl+F filters · Esc closes",
                format_count(self.files.len(), "largest file", "largest files"),
                format_size(total)
            );
        }
        if !self.loaded {
            return "Loading timeline…".to_owned();
        }
        format!(
            "{} changed this week   ·   Enter reveals   ·   Esc closes",
            format_count(self.files.len(), "file", "files")
        )
    }

    /// Draws the list in `rect`; returns a path to reveal (double click).
    pub fn ui(&mut self, ui: &mut Ui, rect: Rect, home: Option<&Path>) -> Option<PathBuf> {
        ui.painter().rect_filled(rect, 0, theme::panel());
        let inner = rect.shrink2(vec2(theme::PREVIEW_PADDING, 10.0));
        let mut child = ui.new_child(UiBuilder::new().max_rect(inner));
        if self.lines.is_empty() {
            let text = match (&self.mode, self.loaded) {
                (_, false) => "Loading…",
                (Mode::Recent, true) => "Nothing changed in the indexed folders this week",
                (Mode::Largest { .. }, true) => "No files here",
            };
            child.painter().text(
                inner.center(),
                Align2::CENTER_CENTER,
                text,
                theme::ui_font(theme::ROW_FONT_SIZE),
                theme::text_dim(),
            );
            return None;
        }
        let mut area = ScrollArea::vertical().auto_shrink([false, false]);
        if std::mem::take(&mut self.scroll_to_selected)
            && let Some(offset) = scroll_into_view(
                self.selected,
                ROW_HEIGHT,
                self.scroll_offset,
                inner.height(),
            )
        {
            area = area.vertical_scroll_offset(offset);
        }
        let mut reveal = None;
        let output = area.show_rows(&mut child, ROW_HEIGHT, self.lines.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for l in range {
                let sense = if matches!(self.lines[l], Line::File(_)) {
                    Sense::click()
                } else {
                    Sense::hover()
                };
                let (row, response) =
                    ui.allocate_exact_size(vec2(ui.available_width(), ROW_HEIGHT), sense);
                match self.lines[l] {
                    Line::Header(p, count) => paint_header(ui, row, p, count),
                    Line::File(i) => {
                        paint_file(
                            ui,
                            row,
                            &self.files[i],
                            l == self.selected,
                            response.hovered(),
                            self.today_start,
                            home,
                        );
                        if response.clicked() {
                            self.selected = l;
                        }
                        if response.double_clicked() {
                            reveal = Some(self.files[i].path.clone());
                        }
                    }
                }
            }
        });
        self.scroll_offset = output.state.offset.y;
        reveal
    }
}

fn paint_header(ui: &Ui, row: Rect, p: Period, count: usize) {
    let painter = ui.painter();
    let y = row.bottom() - 12.0;
    let title = painter.text(
        pos2(row.left() + 6.0, y),
        Align2::LEFT_BOTTOM,
        p.title(),
        theme::ui_bold_font(theme::TITLE_FONT_SIZE + 1.0),
        theme::ember(),
    );
    painter.text(
        pos2(title.right() + 10.0, y),
        Align2::LEFT_BOTTOM,
        format_count(count, "file", "files"),
        theme::mono_font(theme::STATUS_FONT_SIZE - 1.0),
        theme::text_dim(),
    );
    painter.hline(
        (title.right() + 90.0)..=row.right(),
        y - 6.0,
        theme::divider(),
    );
}

fn paint_file(
    ui: &Ui,
    row: Rect,
    f: &Found,
    selected: bool,
    hovered: bool,
    today_start: i64,
    home: Option<&Path>,
) {
    let painter = ui.painter();
    let pill = row.shrink2(vec2(0.0, 2.0));
    if selected {
        painter.rect_filled(pill, theme::ROW_RADIUS, theme::selection());
    } else if hovered {
        painter.rect_filled(pill, theme::ROW_RADIUS, theme::hover_fill());
    }
    finder::icon(painter, row.left() + 14.0, row.center().y, false);
    let text_left = row.left() + 14.0 + theme::ROW_ICON_SIZE + 14.0;
    let time_w = 190.0;
    let name_w = ((row.width() - time_w) * 0.45).max(120.0);
    let name = painter.layout_job(finder::dim_line(
        &f.name,
        theme::ui_font(theme::ROW_FONT_SIZE),
        name_w,
    ));
    painter.galley(
        pos2(text_left, row.center().y - name.size().y / 2.0),
        name,
        theme::text(),
    );
    let parent_left = text_left + name_w + 16.0;
    let parent_w = row.right() - time_w - parent_left;
    let parent = painter.layout_job(finder::dim_line(
        &finder::tilde(&f.parent, home),
        theme::mono_font(theme::STATUS_FONT_SIZE - 1.0),
        parent_w,
    ));
    painter.galley(
        pos2(parent_left, row.center().y - parent.size().y / 2.0),
        parent,
        theme::text_dim(),
    );
    painter.text(
        pos2(row.right() - 14.0, row.center().y),
        Align2::RIGHT_CENTER,
        format!(
            "{}   {}",
            format_size(f.size),
            short_time(f.modified, today_start)
        ),
        theme::mono_font(theme::STATUS_FONT_SIZE - 1.0),
        theme::text_dim(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, modified: i64) -> Found {
        Found {
            path: PathBuf::from(format!("/x/{name}")),
            name: name.into(),
            parent: "/x".into(),
            is_dir: false,
            size: 1,
            modified,
            matched: Vec::new(),
        }
    }

    #[test]
    fn groups_files_under_headers_and_skips_headers_when_moving() {
        let day = 86_400;
        let today = 100 * day;
        let files = vec![
            file("a", today + 10),
            file("b", today + 5),
            file("c", today - 10),
            file("d", today - 3 * day),
            file("old", today - 30 * day),
        ];
        let got = lines(&files, today);
        assert_eq!(
            got,
            [
                Line::Header(Period::Today, 2),
                Line::File(0),
                Line::File(1),
                Line::Header(Period::Yesterday, 1),
                Line::File(2),
                Line::Header(Period::ThisWeek, 1),
                Line::File(3),
            ]
        );
        let mut view = TimelineView {
            today_start: today,
            waiting: Some(1),
            ..Default::default()
        };
        view.receive(1, files);
        assert_eq!(view.selected_path(), Some(PathBuf::from("/x/a")));
        view.move_by(2);
        assert_eq!(view.selected_path(), Some(PathBuf::from("/x/c")));
        view.move_by(10);
        assert_eq!(view.selected_path(), Some(PathBuf::from("/x/d")));
        view.move_by(-10);
        assert_eq!(view.selected_path(), Some(PathBuf::from("/x/a")));
    }

    #[test]
    fn largest_mode_lists_files_without_headers_and_drops_trashed_ones() {
        let mut view = TimelineView::largest(PathBuf::from("/x"));
        assert_eq!(view.title(), "Largest files");
        view.waiting = Some(3);
        view.receive_largest(
            3,
            vec![file("big", 0), file("mid", 0), file("small", 0)],
            true,
        );
        assert_eq!(view.lines, [Line::File(0), Line::File(1), Line::File(2)]);
        assert!(
            view.status().contains("3 largest files"),
            "{}",
            view.status()
        );
        assert!(view.status().contains("walked"));
        view.move_by(1);
        view.remove(Path::new("/x/mid"));
        assert_eq!(view.selected_path(), Some(PathBuf::from("/x/small")));
        view.set_query(" ext:mp4 ");
        assert_eq!(view.query(), Some("ext:mp4"));
    }
}
