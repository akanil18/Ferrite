//! Editable path bar (Ctrl+L or click the breadcrumb): a text field with
//! ghost-text completion and a dropdown. Tab completes, Enter goes, Esc
//! cancels. Completions come from an off-thread listing of the typed folder.

use std::path::{MAIN_SEPARATOR, Path, PathBuf};

use egui::text::{CCursor, CCursorRange};
use egui::{Id, Key, Modifiers, Rect, Sense, TextEdit, Ui, UiBuilder, pos2, vec2};
use ferrite_core::entry::Entry;
use ferrite_core::jobs::JobHandle;
use ferrite_core::listing::ListingMsg;

use crate::workers::{Event, Workers};
use crate::{popup, theme};

const MAX_MATCHES: usize = 8;

/// What the path editor wants after a frame.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Editing,
    Cancel,
    /// Show `dir`, selecting `select` if given.
    Navigate {
        dir: PathBuf,
        select: Option<String>,
    },
}

pub struct PathEdit {
    pub text: String,
    selected: usize,
    /// Folder whose entries are offered as completions.
    dir: Option<PathBuf>,
    entries: Vec<Entry>,
    job: Option<JobHandle>,
    move_cursor_to_end: bool,
    opened_at: Option<f64>,
}

impl PathEdit {
    /// Starts editing with `start` and a trailing separator.
    pub fn new(start: &Path) -> Self {
        let mut text = start.display().to_string();
        if !text.ends_with(['/', '\\']) {
            text.push(MAIN_SEPARATOR);
        }
        Self {
            text,
            selected: 0,
            dir: None,
            entries: Vec::new(),
            job: None,
            move_cursor_to_end: true,
            opened_at: None,
        }
    }

    /// Applies a completion listing if it is ours; otherwise hands it back.
    pub fn handle(&mut self, event: Event) -> Option<Event> {
        match event {
            Event::Listing { job, msg } if self.job.as_ref().map(JobHandle::id) == Some(job) => {
                match msg {
                    ListingMsg::Chunk(mut chunk) => self.entries.append(&mut chunk),
                    ListingMsg::Done(all) => {
                        self.entries = all;
                        self.job = None;
                    }
                    ListingMsg::Failed(_) => {
                        self.entries.clear();
                        self.job = None;
                    }
                    ListingMsg::Hidden(_) => {}
                }
                None
            }
            other => Some(other),
        }
    }

    /// Current completions for the typed prefix.
    pub fn matches(&self) -> Vec<&Entry> {
        let (_, prefix) = split_input(&self.text);
        matches(&self.entries, prefix)
    }

    /// Draws the editor inside the path bar `bar`.
    pub fn ui(
        &mut self,
        ui: &mut Ui,
        bar: Rect,
        workers: &mut Workers,
        home: Option<&Path>,
    ) -> Outcome {
        let ctx = ui.ctx().clone();
        self.refresh_completions(workers, home);
        let matches: Vec<Entry> = self.matches().into_iter().cloned().collect();
        self.selected = self.selected.min(matches.len().saturating_sub(1));

        let (esc, enter, tab, down, up) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::Escape),
                i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::Tab),
                i.count_and_consume_key(Modifiers::NONE, Key::ArrowDown),
                i.count_and_consume_key(Modifiers::NONE, Key::ArrowUp),
            )
        });
        if esc {
            return Outcome::Cancel;
        }
        if enter {
            return self.navigate(home);
        }
        if tab && let Some(m) = matches.get(self.selected) {
            self.text = complete(&self.text, &m.name, m.is_dir());
            self.move_cursor_to_end = true;
            self.selected = 0;
        }
        if !matches.is_empty() && down + up > 0 {
            let n = matches.len() as isize;
            self.selected =
                (self.selected as isize + down as isize - up as isize).rem_euclid(n) as usize;
        }

        // The text field, vertically centered in the bar.
        let field = Rect::from_center_size(
            bar.center(),
            vec2(bar.width() - 2.0 * theme::BAR_PADDING_X, 30.0),
        );
        let mut field_ui = ui.new_child(UiBuilder::new().max_rect(field));
        let id = Id::new("ferrite_path_edit");
        ui.painter().rect_filled(
            field.expand2(vec2(10.0, 4.0)),
            theme::ROW_RADIUS,
            theme::sunk(),
        );
        let output = TextEdit::singleline(&mut self.text)
            .id(id)
            .font(theme::mono_font(theme::PATH_FONT_SIZE))
            .text_color(theme::text())
            .frame(egui::Frame::NONE)
            .desired_width(field.width())
            .show(&mut field_ui);
        let response = output.response.response.clone();
        response.request_focus();
        if response.changed() {
            self.selected = 0;
        }
        if std::mem::take(&mut self.move_cursor_to_end)
            && let Some(mut state) = TextEdit::load_state(&ctx, id)
        {
            let end = CCursor::new(self.text.chars().count());
            state.cursor.set_char_range(Some(CCursorRange::one(end)));
            TextEdit::store_state(&ctx, id, state);
        }

        // Ghost text: the rest of the best completion, dimmed.
        let (_, prefix) = split_input(&self.text);
        if !prefix.is_empty()
            && let Some(m) = matches.get(self.selected)
        {
            let rest = ghost_suffix(prefix, &m.name, m.is_dir());
            let pos = output.galley_pos + vec2(output.galley.size().x, 0.0);
            ui.painter().text(
                pos,
                egui::Align2::LEFT_TOP,
                rest,
                theme::mono_font(theme::PATH_FONT_SIZE),
                theme::with_opacity(theme::text(), 0.35),
            );
        }

        if let Some(name) = self.dropdown(&ctx, bar, &matches) {
            let is_dir = matches.iter().any(|m| m.name == name && m.is_dir());
            self.text = complete(&self.text, &name, is_dir);
            self.move_cursor_to_end = true;
        }
        Outcome::Editing
    }

    /// Lists the folder being typed in, if it changed.
    fn refresh_completions(&mut self, workers: &mut Workers, home: Option<&Path>) {
        let (dir_part, _) = split_input(&self.text);
        let dir = (!dir_part.is_empty()).then(|| expand_home(dir_part, home));
        if dir == self.dir {
            return;
        }
        self.entries.clear();
        self.job = dir.clone().map(|d| workers.list(d, None));
        self.dir = dir;
    }

    fn navigate(&self, home: Option<&Path>) -> Outcome {
        let text = self.text.trim();
        if text.is_empty() {
            return Outcome::Cancel;
        }
        let (dir_part, name) = split_input(text);
        // A file name typed in full: show its folder with the file selected.
        if !name.is_empty()
            && let Some(file) = self
                .entries
                .iter()
                .find(|e| !e.is_dir() && e.name.eq_ignore_ascii_case(name))
        {
            return Outcome::Navigate {
                dir: expand_home(dir_part, home),
                select: Some(file.name.clone()),
            };
        }
        let trimmed = text.trim_end_matches(['/', '\\']);
        let path = if trimmed.is_empty() || trimmed.ends_with(':') {
            text
        } else {
            trimmed
        };
        Outcome::Navigate {
            dir: expand_home(path, home),
            select: None,
        }
    }

    fn dropdown(&mut self, ctx: &egui::Context, bar: Rect, matches: &[Entry]) -> Option<String> {
        if matches.is_empty() {
            return None;
        }
        let opened_at = *self.opened_at.get_or_insert_with(|| ctx.input(|i| i.time));
        let width = 460.0_f32.min(bar.width() - 40.0);
        let top = pos2(
            bar.left() + theme::BAR_PADDING_X + width / 2.0,
            bar.bottom() + 6.0,
        );
        let mut picked = None;
        popup::show(
            ctx,
            Id::new("ferrite_path_dropdown"),
            top,
            width,
            opened_at,
            |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                for (i, m) in matches.iter().enumerate() {
                    let (rect, response) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
                    let painter = ui.painter();
                    if i == self.selected {
                        painter.rect_filled(rect, theme::ROW_RADIUS, theme::selection());
                    } else if response.hovered() {
                        painter.rect_filled(rect, theme::ROW_RADIUS, theme::hover_fill());
                    }
                    let color = if m.is_dir() {
                        theme::folder()
                    } else {
                        theme::file()
                    };
                    painter.circle_filled(pos2(rect.left() + 16.0, rect.center().y), 4.0, color);
                    let mut label = m.name.clone();
                    if m.is_dir() {
                        label.push(MAIN_SEPARATOR);
                    }
                    painter.text(
                        pos2(rect.left() + 30.0, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        label,
                        theme::mono_font(theme::PATH_FONT_SIZE - 1.0),
                        theme::text(),
                    );
                    if response.clicked() {
                        picked = Some(m.name.clone());
                    }
                }
            },
        );
        picked
    }
}

fn is_sep(c: char) -> bool {
    c == '/' || (cfg!(windows) && c == '\\')
}

/// Splits typed text into the folder part (up to and including the last
/// separator) and the name prefix after it.
pub fn split_input(text: &str) -> (&str, &str) {
    match text.rfind(is_sep) {
        Some(i) => (&text[..=i], &text[i + 1..]),
        None => ("", text),
    }
}

/// Expands a leading `~` to the home folder.
pub fn expand_home(text: &str, home: Option<&Path>) -> PathBuf {
    match (text.strip_prefix('~'), home) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with(is_sep) => {
            home.join(rest.trim_start_matches(is_sep))
        }
        _ => PathBuf::from(text),
    }
}

/// Entries whose name starts with `prefix` (ignoring case), folders first.
pub fn matches<'a>(entries: &'a [Entry], prefix: &str) -> Vec<&'a Entry> {
    let lower = prefix.to_lowercase();
    let mut out: Vec<&Entry> = entries
        .iter()
        .filter(|e| e.name.to_lowercase().starts_with(&lower))
        .collect();
    out.sort_by_key(|e| !e.is_dir());
    out.truncate(MAX_MATCHES);
    out
}

/// Replaces the typed prefix with `name` (plus a separator for folders).
pub fn complete(text: &str, name: &str, is_dir: bool) -> String {
    let (dir_part, _) = split_input(text);
    let mut out = format!("{dir_part}{name}");
    if is_dir {
        out.push(MAIN_SEPARATOR);
    }
    out
}

/// The part of `name` still to be typed after `prefix`.
pub fn ghost_suffix(prefix: &str, name: &str, is_dir: bool) -> String {
    let mut rest: String = name.chars().skip(prefix.chars().count()).collect();
    if is_dir {
        rest.push(MAIN_SEPARATOR);
    }
    rest
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrite_core::entry::EntryKind;

    fn entry(name: &str, dir: bool) -> Entry {
        Entry {
            name: name.into(),
            kind: if dir { EntryKind::Dir } else { EntryKind::File },
            size: 0,
            modified: None,
            hidden: false,
            system: false,
            is_symlink: false,
        }
    }

    #[test]
    fn splits_folder_and_prefix() {
        assert_eq!(split_input("/home/me/pro"), ("/home/me/", "pro"));
        assert_eq!(split_input("/home/me/"), ("/home/me/", ""));
        assert_eq!(split_input("pro"), ("", "pro"));
        #[cfg(windows)]
        assert_eq!(split_input(r"C:\Users\me\Doc"), (r"C:\Users\me\", "Doc"));
    }

    #[test]
    fn expands_home() {
        let home = Path::new("/home/me");
        assert_eq!(expand_home("~", Some(home)), PathBuf::from("/home/me"));
        assert_eq!(expand_home("~/src", Some(home)), home.join("src"));
        assert_eq!(expand_home("~other", Some(home)), PathBuf::from("~other"));
        assert_eq!(expand_home("~/x", None), PathBuf::from("~/x"));
    }

    #[test]
    fn matches_ignore_case_and_put_folders_first() {
        let entries = [
            entry("project.txt", false),
            entry("Projects", true),
            entry("other", true),
        ];
        let m: Vec<&str> = matches(&entries, "pro")
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(m, ["Projects", "project.txt"]);
        assert_eq!(matches(&entries, "").len(), 3);
    }

    #[test]
    fn completes_and_ghosts() {
        let sep = MAIN_SEPARATOR;
        assert_eq!(
            complete("/home/me/pro", "Projects", true),
            format!("/home/me/Projects{sep}")
        );
        assert_eq!(
            complete("/home/me/re", "readme.md", false),
            "/home/me/readme.md"
        );
        assert_eq!(ghost_suffix("pro", "Projects", true), format!("jects{sep}"));
        assert_eq!(ghost_suffix("", "a", false), "a");
    }

    #[test]
    fn enter_navigates_to_folders_and_reveals_files() {
        let mut edit = PathEdit::new(Path::new("/tmp"));
        edit.text = "/tmp/notes.TXT".into();
        edit.entries = vec![entry("notes.txt", false)];
        assert_eq!(
            edit.navigate(None),
            Outcome::Navigate {
                dir: PathBuf::from("/tmp/"),
                select: Some("notes.txt".into())
            }
        );
        edit.text = "/tmp/sub/".into();
        assert_eq!(
            edit.navigate(None),
            Outcome::Navigate {
                dir: PathBuf::from("/tmp/sub"),
                select: None
            }
        );
        edit.text = "   ".into();
        assert_eq!(edit.navigate(None), Outcome::Cancel);
    }

    #[test]
    fn completion_listing_is_tracked_by_job() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("alpha")).unwrap();
        let mut workers = Workers::new(|| {});
        let mut edit = PathEdit::new(tmp.path());
        edit.text.push('a');
        edit.refresh_completions(&mut workers, None);
        while edit.job.is_some() {
            let ev = workers
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("listing");
            assert!(edit.handle(ev).is_none());
        }
        assert_eq!(edit.matches()[0].name, "alpha");
    }
}
