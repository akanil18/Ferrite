//! Embedded terminal (Ctrl+T): a shell on a pseudo-terminal (portable-pty,
//! ConPTY on Windows), parsed by vt100 and painted with egui.
//!
//! `egui_term` would be the natural choice but needs an older egui, so this
//! is a small, self-contained replacement. Reading and writing the PTY happen
//! on their own threads; the UI thread only drains a channel and paints.
//!
//! The shell reports its working directory with OSC 7 (set up through the
//! prompt), which lets `cd` in the terminal move the explorer.

use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};

use crossbeam_channel::{Receiver, Sender};
use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, Event, Key, Modifiers, Rect, Sense, Ui, pos2, vec2};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::theme;

const SCROLLBACK: usize = 5000;
const PADDING: f32 = 12.0;

/// vt100 callbacks: the working directory (OSC 7) and window title.
#[derive(Default)]
struct Hooks {
    cwd: Option<PathBuf>,
    title: Option<String>,
    /// Answers to queries (cursor position, device attributes) to send back.
    replies: Vec<u8>,
}

impl vt100::Callbacks for Hooks {
    fn unhandled_osc(&mut self, _: &mut vt100::Screen, params: &[&[u8]]) {
        if let [b"7", url, ..] = params
            && let Some(path) = path_from_file_url(&String::from_utf8_lossy(url))
        {
            self.cwd = Some(path);
        }
    }

    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        i1: Option<u8>,
        _i2: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        match (c, i1, params) {
            // Device status report: cursor position (ConPTY waits for it).
            ('n', None, [[6]]) => {
                let (row, col) = screen.cursor_position();
                self.replies
                    .extend(format!("\x1b[{};{}R", row + 1, col + 1).into_bytes());
            }
            ('n', None, [[5]]) => self.replies.extend_from_slice(b"\x1b[0n"),
            // Primary device attributes: a VT220-ish terminal.
            ('c', None, [] | [[0]]) => self.replies.extend_from_slice(b"\x1b[?62;22c"),
            _ => {}
        }
    }

    fn set_window_title(&mut self, _: &mut vt100::Screen, title: &[u8]) {
        self.title = Some(String::from_utf8_lossy(title).into_owned());
    }
}

/// Most shell output parsed per frame.
const MAX_BYTES_PER_FRAME: usize = 512 * 1024;

pub struct Terminal {
    parser: vt100::Parser<Hooks>,
    output: Receiver<Vec<u8>>,
    input: Sender<Vec<u8>>,
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    size: (u16, u16),
    pub focused: bool,
    /// The folder the shell is in, as it last reported.
    pub cwd: Option<PathBuf>,
    /// The folder we last told the shell to `cd` to, or that it reported.
    pub synced: Option<PathBuf>,
    pub exited: bool,
    scroll: usize,
    /// Output is still queued after this frame's budget.
    pub more_output: bool,
}

impl Terminal {
    /// Starts the user's shell in `dir`. `waker` is called when output
    /// arrives.
    pub fn spawn(dir: &Path, waker: impl Fn() + Send + Sync + 'static) -> Result<Self, String> {
        let size = (24u16, 80u16);
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: size.0,
                cols: size.1,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| e.to_string())?;
        let mut cmd = shell_command();
        cmd.cwd(dir);
        let child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
        let mut writer = pair.master.take_writer().map_err(|e| e.to_string())?;

        let (out_tx, output) = crossbeam_channel::unbounded();
        std::thread::Builder::new()
            .name("ferrite-pty-read".into())
            .spawn(move || {
                let mut buf = vec![0u8; 16 * 1024];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if out_tx.send(buf[..n].to_vec()).is_err() {
                                break;
                            }
                            waker();
                        }
                    }
                }
                // Closing the channel tells the UI the shell is gone.
                drop(out_tx);
                waker();
            })
            .map_err(|e| e.to_string())?;
        let (input, in_rx) = crossbeam_channel::unbounded::<Vec<u8>>();
        std::thread::Builder::new()
            .name("ferrite-pty-write".into())
            .spawn(move || {
                for bytes in in_rx {
                    if writer
                        .write_all(&bytes)
                        .and_then(|()| writer.flush())
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;

        let rows = NonZeroU16::new(size.0).unwrap_or(NonZeroU16::MIN);
        let cols = NonZeroU16::new(size.1).unwrap_or(NonZeroU16::MIN);
        Ok(Self {
            parser: vt100::Parser::new_with_callbacks(rows, cols, SCROLLBACK, Hooks::default()),
            output,
            input,
            master: pair.master,
            child,
            size,
            focused: true,
            cwd: None,
            synced: Some(dir.to_path_buf()),
            exited: false,
            scroll: 0,
            more_output: false,
        })
    }

    /// Feeds pending output to the screen. Returns a new working directory
    /// if the shell reported one.
    pub fn pump(&mut self) -> Option<PathBuf> {
        // A flood (e.g. `cat` of a big file) is parsed over several frames
        // so the UI keeps responding.
        let mut budget = MAX_BYTES_PER_FRAME;
        loop {
            if budget == 0 {
                self.more_output = true;
                break;
            }
            match self.output.try_recv() {
                Ok(bytes) => {
                    budget = budget.saturating_sub(bytes.len());
                    self.parser.process(&bytes);
                    self.more_output = false;
                }
                Err(crossbeam_channel::TryRecvError::Empty) => break,
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    self.exited = true;
                    break;
                }
            }
        }
        let replies = std::mem::take(&mut self.parser.callbacks_mut().replies);
        if !replies.is_empty() {
            self.send(replies);
        }
        let reported = self.parser.callbacks_mut().cwd.take()?;
        if self.cwd.as_ref() == Some(&reported) {
            return None;
        }
        self.cwd = Some(reported.clone());
        self.synced = Some(reported.clone());
        Some(reported)
    }

    pub fn send(&self, bytes: impl Into<Vec<u8>>) {
        let _ = self.input.send(bytes.into());
    }

    /// Makes the shell follow the explorer to `dir` (unless a full-screen
    /// program is running, or it is already there).
    pub fn follow(&mut self, dir: &Path) {
        if self.exited
            || self.synced.as_deref() == Some(dir)
            || self.parser.screen().alternate_screen()
        {
            return;
        }
        self.synced = Some(dir.to_path_buf());
        self.send(cd_command(dir));
    }

    pub fn title(&self) -> Option<&str> {
        self.parser.callbacks().title.as_deref()
    }

    /// Resizes to fit `cols` x `rows`.
    fn resize(&mut self, rows: u16, cols: u16) {
        if (rows, cols) == self.size || rows == 0 || cols == 0 {
            return;
        }
        self.size = (rows, cols);
        let (r, c) = (
            NonZeroU16::new(rows).unwrap_or(NonZeroU16::MIN),
            NonZeroU16::new(cols).unwrap_or(NonZeroU16::MIN),
        );
        self.parser.set_size(r, c);
        let _ = self.master.resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        });
    }

    /// Sends this frame's keyboard input to the shell. Call only while
    /// focused; `toggle` (e.g. Ctrl+T) is left for the app.
    pub fn handle_input(&mut self, ctx: &egui::Context, keep: &[(Key, Modifiers)]) {
        let app_cursor = self.parser.screen().application_cursor();
        let bracketed = self.parser.screen().bracketed_paste();
        let events = ctx.input_mut(|i| {
            let events = std::mem::take(&mut i.events);
            let (kept, ours): (Vec<_>, Vec<_>) = events.into_iter().partition(|e| {
                matches!(e, Event::Key { key, modifiers, .. }
                    if keep.iter().any(|(k, m)| k == key && modifiers.matches_logically(*m)))
            });
            i.events = kept;
            ours
        });
        let mut out = Vec::new();
        for event in events {
            match event {
                Event::Text(text) => out.extend_from_slice(text.as_bytes()),
                Event::Paste(text) => {
                    if bracketed {
                        out.extend_from_slice(b"\x1b[200~");
                    }
                    out.extend_from_slice(
                        text.replace("\r\n", "\r").replace('\n', "\r").as_bytes(),
                    );
                    if bracketed {
                        out.extend_from_slice(b"\x1b[201~");
                    }
                }
                Event::Copy => out.push(0x03), // Ctrl+C
                Event::Cut => out.push(0x18),  // Ctrl+X
                Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => {
                    if let Some(bytes) = encode_key(key, modifiers, app_cursor) {
                        out.extend(bytes);
                    }
                }
                _ => {}
            }
        }
        if !out.is_empty() {
            self.scroll = 0;
            self.parser.screen_mut().set_scrollback(0);
            self.send(out);
        }
    }

    /// Paints the terminal in `rect` and handles focus and scrolling.
    pub fn ui(&mut self, ui: &mut Ui, rect: Rect) {
        let painter = ui.painter().clone();
        painter.rect_filled(rect, 0, theme::sunk());
        painter.hline(
            rect.x_range(),
            rect.top() + 1.0,
            egui::Stroke::new(2.0, theme::teal()),
        );

        let response = ui.interact(rect, egui::Id::new("ferrite_terminal"), Sense::click());
        if response.clicked() {
            self.focused = true;
        } else if ui.input(|i| i.pointer.any_pressed())
            && !response.hovered()
            && ui
                .input(|i| i.pointer.interact_pos())
                .is_some_and(|p| !rect.contains(p))
        {
            self.focused = false;
        }
        if response.hovered() {
            let delta = ui.input(|i| i.smooth_scroll_delta.y);
            if delta != 0.0 {
                let lines = (delta / 18.0).round() as isize;
                let max = SCROLLBACK as isize;
                self.scroll = (self.scroll as isize + lines).clamp(0, max) as usize;
                self.parser.screen_mut().set_scrollback(self.scroll);
                self.scroll = self.parser.screen().scrollback();
            }
        }

        let font = theme::mono_font(theme::CODE_FONT_SIZE);
        let cell_w = painter
            .layout_no_wrap("M".into(), font.clone(), theme::text())
            .size()
            .x;
        let cell_h = (theme::CODE_FONT_SIZE * 1.4).round();
        let inner = rect.shrink(PADDING).with_min_y(rect.top() + PADDING + 2.0);
        let cols = (inner.width() / cell_w).floor().max(2.0) as u16;
        let rows = (inner.height() / cell_h).floor().max(1.0) as u16;
        self.resize(rows, cols);

        let screen = self.parser.screen();
        let (rows, cols) = screen.size();
        for row in 0..rows.get() {
            let y = inner.top() + f32::from(row) * cell_h;
            let mut job = LayoutJob::default();
            for col in 0..cols.get() {
                let Some(cell) = screen.cell(row, col) else {
                    continue;
                };
                if cell.is_wide_continuation() {
                    continue;
                }
                let (mut fg, mut bg) = (color(cell.fgcolor(), true), color(cell.bgcolor(), false));
                if cell.inverse() {
                    std::mem::swap(&mut fg, &mut bg);
                    fg = fg.or(Some(theme::sunk()));
                    bg = bg.or(Some(theme::text()));
                }
                let mut fg = fg.unwrap_or(theme::text());
                if cell.dim() {
                    fg = fg.gamma_multiply(0.6);
                }
                if let Some(bg) = bg {
                    let x = inner.left() + f32::from(col) * cell_w;
                    let w = if cell.is_wide() { 2.0 } else { 1.0 } * cell_w;
                    painter.rect_filled(Rect::from_min_size(pos2(x, y), vec2(w, cell_h)), 0, bg);
                }
                let text = if cell.has_contents() {
                    cell.contents()
                } else {
                    " "
                };
                let mut format = TextFormat::simple(
                    if cell.bold() {
                        theme::mono_medium_font(theme::CODE_FONT_SIZE)
                    } else {
                        font.clone()
                    },
                    fg,
                );
                format.italics = cell.italic();
                if cell.underline() {
                    format.underline = egui::Stroke::new(1.0, fg);
                }
                job.append(text, 0.0, format);
            }
            let galley = painter.layout_job(job);
            painter.galley(
                pos2(inner.left(), y + (cell_h - galley.size().y) / 2.0),
                galley,
                theme::text(),
            );
        }

        if !screen.hide_cursor() && self.scroll == 0 {
            let (r, c) = screen.cursor_position();
            let at = pos2(
                inner.left() + f32::from(c) * cell_w,
                inner.top() + f32::from(r) * cell_h,
            );
            let cursor = Rect::from_min_size(at, vec2(cell_w, cell_h));
            if self.focused {
                painter.rect_filled(cursor, 2, theme::with_opacity(theme::ember(), 0.75));
            } else {
                painter.rect_stroke(
                    cursor,
                    2,
                    egui::Stroke::new(1.0, theme::ember()),
                    egui::StrokeKind::Inside,
                );
            }
        }
        if self.exited {
            painter.text(
                rect.right_top() + vec2(-PADDING, PADDING),
                egui::Align2::RIGHT_TOP,
                "shell exited · Ctrl+T to close",
                theme::mono_font(theme::STATUS_FONT_SIZE - 1.0),
                theme::text_dim(),
            );
        }
        if self.focused {
            // Focus ring: keys go to the shell.
            painter.rect_stroke(
                rect.shrink(1.0),
                6,
                egui::Stroke::new(1.5, theme::with_opacity(theme::ember(), 0.7)),
                egui::StrokeKind::Inside,
            );
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

/// The user's shell, set up to report its folder with OSC 7.
fn shell_command() -> CommandBuilder {
    if cfg!(windows) {
        let mut cmd = CommandBuilder::new("powershell.exe");
        // The prompt reports the folder (OSC 7), then prints as usual.
        let prompt = "function global:prompt { $p = $executionContext.SessionState.Path.CurrentLocation.ProviderPath; \
             [Console]::Write([char]27 + ']7;file://localhost/' + ($p -replace '\\\\','/') + [char]7); \
             'PS ' + $p + '> ' }";
        cmd.args(["-NoLogo", "-NoExit", "-Command", prompt]);
        cmd
    } else {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".to_owned());
        let mut cmd = CommandBuilder::new(shell);
        // bash runs PROMPT_COMMAND before each prompt; fish and many zsh
        // setups emit OSC 7 on their own.
        cmd.env(
            "PROMPT_COMMAND",
            r#"printf '\033]7;file://%s%s\007' "${HOSTNAME:-localhost}" "$PWD""#,
        );
        cmd.env("TERM", "xterm-256color");
        cmd
    }
}

/// `cd` to `dir`, quoted for the shell, then Enter.
pub fn cd_command(dir: &Path) -> String {
    let path = dir.to_string_lossy().replace(['\r', '\n'], "");
    let quoted = if cfg!(windows) {
        path.replace('\'', "''")
    } else {
        path.replace('\'', r"'\''")
    };
    format!("cd '{quoted}'\r")
}

/// `file://host/C:/Users/me` or `file://host/home/me` -> a path.
pub fn path_from_file_url(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let path = &rest[rest.find('/')?..];
    let path = percent_decode(path);
    // Windows: "/C:/Users/me" -> "C:/Users/me".
    let bytes = path.as_bytes();
    let path = if bytes.len() > 2 && bytes[0] == b'/' && bytes[2] == b':' {
        path[1..].to_owned()
    } else {
        path
    };
    Some(PathBuf::from(path))
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(b) = u8::from_str_radix(&s[i + 1..i + 3], 16)
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Bytes a key press sends to the shell (xterm conventions).
pub fn encode_key(key: Key, m: Modifiers, app_cursor: bool) -> Option<Vec<u8>> {
    let csi = |s: &str| format!("\x1b[{s}").into_bytes();
    let arrow = |c: char| {
        if m.ctrl || m.command {
            format!("\x1b[1;5{c}").into_bytes()
        } else if app_cursor {
            format!("\x1bO{c}").into_bytes()
        } else {
            format!("\x1b[{c}").into_bytes()
        }
    };
    if (m.ctrl || m.command) && !m.alt {
        let name = key.name();
        if name.len() == 1 && name.as_bytes()[0].is_ascii_alphabetic() {
            return Some(vec![name.as_bytes()[0].to_ascii_uppercase() - b'@']);
        }
        match key {
            Key::OpenBracket => return Some(vec![0x1b]),
            Key::Backslash => return Some(vec![0x1c]),
            Key::CloseBracket => return Some(vec![0x1d]),
            Key::Space => return Some(vec![0]),
            _ => {}
        }
    }
    Some(match key {
        Key::Enter => vec![b'\r'],
        Key::Backspace => vec![0x7f],
        Key::Tab if m.shift => csi("Z"),
        Key::Tab => vec![b'\t'],
        Key::Escape => vec![0x1b],
        Key::ArrowUp => arrow('A'),
        Key::ArrowDown => arrow('B'),
        Key::ArrowRight => arrow('C'),
        Key::ArrowLeft => arrow('D'),
        Key::Home => csi("H"),
        Key::End => csi("F"),
        Key::Insert => csi("2~"),
        Key::Delete => csi("3~"),
        Key::PageUp => csi("5~"),
        Key::PageDown => csi("6~"),
        Key::F1 => b"\x1bOP".to_vec(),
        Key::F2 => b"\x1bOQ".to_vec(),
        Key::F3 => b"\x1bOR".to_vec(),
        Key::F4 => b"\x1bOS".to_vec(),
        Key::F5 => csi("15~"),
        Key::F6 => csi("17~"),
        Key::F7 => csi("18~"),
        Key::F8 => csi("19~"),
        Key::F9 => csi("20~"),
        Key::F10 => csi("21~"),
        Key::F11 => csi("23~"),
        Key::F12 => csi("24~"),
        _ => return None, // printable keys arrive as text events
    })
}

/// A vt100 color on the Ferrite palette; `None` is the default.
fn color(c: vt100::Color, _fg: bool) -> Option<Color32> {
    match c {
        vt100::Color::Default => None,
        vt100::Color::Idx(i) => Some(theme::ansi_color(i)),
        vt100::Color::Rgb(r, g, b) => Some(Color32::from_rgb(r, g, b)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_encode_like_xterm() {
        let none = Modifiers::NONE;
        assert_eq!(encode_key(Key::Enter, none, false), Some(b"\r".to_vec()));
        assert_eq!(
            encode_key(Key::ArrowUp, none, false),
            Some(b"\x1b[A".to_vec())
        );
        assert_eq!(
            encode_key(Key::ArrowUp, none, true),
            Some(b"\x1bOA".to_vec())
        );
        assert_eq!(encode_key(Key::C, Modifiers::CTRL, false), Some(vec![3]));
        assert_eq!(encode_key(Key::D, Modifiers::CTRL, false), Some(vec![4]));
        assert_eq!(
            encode_key(Key::Delete, none, false),
            Some(b"\x1b[3~".to_vec())
        );
        assert_eq!(
            encode_key(Key::A, none, false),
            None,
            "letters come as text"
        );
    }

    #[test]
    fn file_urls_become_paths() {
        assert_eq!(
            path_from_file_url("file://host/C:/Users/me/My%20Docs"),
            Some(PathBuf::from("C:/Users/me/My Docs"))
        );
        assert_eq!(
            path_from_file_url("file://localhost/home/me"),
            Some(PathBuf::from("/home/me"))
        );
        assert_eq!(path_from_file_url("http://x/y"), None);
    }

    #[test]
    fn cd_quotes_paths() {
        if cfg!(windows) {
            assert_eq!(
                cd_command(Path::new(r"C:\it's here")),
                "cd 'C:\\it''s here'\r"
            );
        } else {
            assert_eq!(cd_command(Path::new("/tmp/it's")), "cd '/tmp/it'\\''s'\r");
        }
    }

    #[test]
    fn osc7_updates_the_folder() {
        let mut parser = vt100::Parser::new_with_callbacks(
            NonZeroU16::new(5).unwrap(),
            NonZeroU16::new(20).unwrap(),
            0,
            Hooks::default(),
        );
        parser.process(b"\x1b]7;file://h/home/me/src\x07hello");
        assert_eq!(parser.callbacks().cwd, Some(PathBuf::from("/home/me/src")));
        assert!(parser.screen().contents().starts_with("hello"));
    }

    /// Runs a real shell: `cd` in the terminal is reported back (OSC 7).
    #[test]
    fn shell_reports_its_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let sub = tmp.path().join("sub dir");
        std::fs::create_dir(&sub).unwrap();
        let Ok(mut term) = Terminal::spawn(tmp.path(), || {}) else {
            eprintln!("no pty available; skipping");
            return;
        };
        term.send(cd_command(&sub));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut seen = None;
        while std::time::Instant::now() < deadline {
            if let Some(dir) = term.pump() {
                seen = Some(dir.clone());
                if dir.ends_with("sub dir") {
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        if seen.is_none() {
            eprintln!("SCREEN:\n{}", term.parser.screen().contents());
        }
        let seen = seen.expect("the shell never reported a folder");
        assert!(seen.ends_with("sub dir"), "{seen:?}");
    }
}
