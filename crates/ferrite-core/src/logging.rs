//! A small file logger for the `log` crate, plus panic reporting.
//!
//! Lines go through a channel to a writer thread, so logging never touches
//! the disk on the calling (UI) thread. The file is `ferrite.log`; when it
//! passes [`MAX_BYTES`] it becomes `ferrite.old.log` and a new one starts.
//!
//! [`install_panic_hook`] logs every panic with a backtrace. A panic on the
//! main thread ends the app, so it is also written to `crash.log`, which the
//! next start reports ([`take_crash_report`]). Panics in background threads
//! are caught where they happen (see the UI's workers) and only logged.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crossbeam_channel::Sender;
use log::{Level, LevelFilter, Log, Metadata, Record};

/// Size at which the log file is rotated.
pub const MAX_BYTES: u64 = 1024 * 1024;
pub const LOG_FILE: &str = "ferrite.log";
pub const OLD_LOG_FILE: &str = "ferrite.old.log";
pub const CRASH_FILE: &str = "crash.log";

struct FileLogger {
    tx: Sender<String>,
}

static LOGGER: OnceLock<FileLogger> = OnceLock::new();

impl Log for FileLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let line = format_line(record.level(), record.target(), &record.args().to_string());
        if cfg!(debug_assertions) {
            eprint!("{line}");
        }
        let _ = self.tx.send(line);
    }

    fn flush(&self) {}
}

fn format_line(level: Level, target: &str, message: &str) -> String {
    let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
    format!("{now} {level:<5} {target}: {message}\n")
}

/// The level from `FERRITE_LOG` (error, warn, info, debug, trace), else info.
pub fn level_from_env() -> LevelFilter {
    std::env::var("FERRITE_LOG")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(LevelFilter::Info)
}

/// Changes how much is logged to `level`'s name. `FERRITE_LOG` wins over
/// it; false if there is no such level.
pub fn set_level(level: &str) -> bool {
    let Ok(level) = level.trim().parse::<LevelFilter>() else {
        return false;
    };
    if std::env::var_os("FERRITE_LOG").is_none() {
        log::set_max_level(level);
    }
    true
}

/// Starts logging to `dir/ferrite.log`. Safe to call more than once (only
/// the first call counts). Returns false if the logger could not start.
pub fn init(dir: &Path, level: LevelFilter) -> bool {
    let (tx, rx) = crossbeam_channel::unbounded::<String>();
    let dir = dir.to_path_buf();
    let spawned = std::thread::Builder::new()
        .name("ferrite-log".into())
        .spawn(move || {
            let mut writer = Writer::new(dir);
            for line in rx {
                writer.write(&line);
            }
        });
    if spawned.is_err() {
        return false;
    }
    if LOGGER.set(FileLogger { tx }).is_err() {
        return false;
    }
    let logger = LOGGER.get().expect("just set");
    log::set_logger(logger).is_ok() && {
        log::set_max_level(level);
        true
    }
}

/// Appends lines to the log file, rotating it when it grows too big.
struct Writer {
    dir: PathBuf,
    file: Option<File>,
    size: u64,
}

impl Writer {
    fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            file: None,
            size: 0,
        }
    }

    fn write(&mut self, line: &str) {
        if self.file.is_none() || self.size >= MAX_BYTES {
            self.open();
        }
        if let Some(file) = &mut self.file
            && file.write_all(line.as_bytes()).is_ok()
        {
            self.size += line.len() as u64;
        }
    }

    fn open(&mut self) {
        let path = self.dir.join(LOG_FILE);
        let _ = fs::create_dir_all(&self.dir);
        let size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if size >= MAX_BYTES {
            self.file = None;
            let _ = fs::rename(&path, self.dir.join(OLD_LOG_FILE));
        }
        self.file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok();
        self.size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    }
}

/// Logs every panic with a backtrace; a panic on the main thread is also
/// written to `dir/crash.log` (the app is about to end).
pub fn install_panic_hook(dir: &Path) {
    let crash = dir.join(CRASH_FILE);
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("unnamed");
        let backtrace = std::backtrace::Backtrace::force_capture();
        let report = format!(
            "Ferrite {} panicked on thread '{name}': {info}\n\n{backtrace}\n",
            env!("CARGO_PKG_VERSION")
        );
        log::error!("{report}");
        if name == "main" {
            let _ = fs::create_dir_all(crash.parent().unwrap_or(Path::new(".")));
            let _ = fs::write(&crash, format_line(Level::Error, "crash", &report));
        }
        default(info);
    }));
}

/// The crash report left by the last run, if any; it is renamed so it is
/// reported once. Call off the UI thread (it touches the disk).
pub fn take_crash_report(dir: &Path) -> Option<PathBuf> {
    let crash = dir.join(CRASH_FILE);
    if !crash.is_file() {
        return None;
    }
    let seen = dir.join("crash.seen.log");
    fs::rename(&crash, &seen).ok()?;
    Some(seen)
}

/// The text of a panic payload (what `panic!` was given).
pub fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writer_rotates_big_files() {
        let tmp = tempfile::tempdir().unwrap();
        let big = "x".repeat(MAX_BYTES as usize);
        fs::write(tmp.path().join(LOG_FILE), &big).unwrap();
        let mut w = Writer::new(tmp.path().to_path_buf());
        w.write("fresh line\n");
        assert_eq!(
            fs::read_to_string(tmp.path().join(LOG_FILE)).unwrap(),
            "fresh line\n"
        );
        assert_eq!(
            fs::metadata(tmp.path().join(OLD_LOG_FILE)).unwrap().len(),
            MAX_BYTES
        );
    }

    #[test]
    fn crash_report_is_reported_once() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(take_crash_report(tmp.path()).is_none());
        fs::write(tmp.path().join(CRASH_FILE), "boom").unwrap();
        let seen = take_crash_report(tmp.path()).unwrap();
        assert_eq!(fs::read_to_string(seen).unwrap(), "boom");
        assert!(take_crash_report(tmp.path()).is_none());
    }

    #[test]
    fn panic_messages_are_read() {
        let caught = std::panic::catch_unwind(|| panic!("bad {}", 1)).unwrap_err();
        assert_eq!(panic_message(&*caught), "bad 1");
        let caught = std::panic::catch_unwind(|| panic!("static")).unwrap_err();
        assert_eq!(panic_message(&*caught), "static");
    }

    #[test]
    fn lines_have_time_level_and_target() {
        let line = format_line(Level::Warn, "ferrite_ui", "hello");
        assert!(line.ends_with(" WARN  ferrite_ui: hello\n"), "{line}");
    }
}
