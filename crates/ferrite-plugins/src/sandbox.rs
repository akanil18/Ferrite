//! What plugins get instead of Lua's `io` and `os` libraries: bounded file
//! reads and folder listings, and starting programs hidden, with a time
//! limit after which they are killed.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Default and largest `ferrite.fs.read` sizes.
pub const READ_DEFAULT: usize = 1024 * 1024;
pub const READ_MAX: usize = 16 * 1024 * 1024;
/// Most entries `ferrite.fs.list` returns.
pub const LIST_MAX: usize = 10_000;
/// Most bytes kept of a program's stdout and of its stderr.
pub const OUTPUT_MAX: usize = 1024 * 1024;

/// Reads up to `max` bytes of `path` (capped at [`READ_MAX`]) as text.
pub fn read(path: &Path, max: Option<usize>) -> std::io::Result<String> {
    let max = max.unwrap_or(READ_DEFAULT).min(READ_MAX);
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(max as u64)
        .read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// One folder entry for `ferrite.fs.list`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListEntry {
    pub name: String,
    pub dir: bool,
    pub size: u64,
}

/// The entries of `dir`, sorted by name, at most [`LIST_MAX`].
pub fn list(dir: &Path) -> std::io::Result<Vec<ListEntry>> {
    let mut out: Vec<ListEntry> = std::fs::read_dir(dir)?
        .flatten()
        .take(LIST_MAX)
        .map(|e| {
            let meta = e.metadata().ok();
            ListEntry {
                name: e.file_name().to_string_lossy().into_owned(),
                dir: meta.as_ref().is_some_and(std::fs::Metadata::is_dir),
                size: meta.as_ref().map_or(0, std::fs::Metadata::len),
            }
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// How a program started by `ferrite.run` ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunOutput {
    /// Exit code; `None` when it was killed or ended by a signal.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    /// It ran past its time limit and was killed.
    pub timed_out: bool,
}

/// Runs `program` with `args` (no shell, no console window on Windows),
/// killing it after `limit`.
pub fn run(
    program: &str,
    args: &[String],
    cwd: Option<&Path>,
    limit: Duration,
) -> std::io::Result<RunOutput> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn()?;
    let stdout = collect(child.stdout.take());
    let stderr = collect(child.stderr.take());

    let start = Instant::now();
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if start.elapsed() >= limit {
            timed_out = true;
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    // Programs it started may still hold the pipes open: don't wait long.
    let grace = Duration::from_millis(200);
    Ok(RunOutput {
        code: status.and_then(|s| s.code()),
        stdout: stdout.recv_timeout(grace).unwrap_or_default(),
        stderr: stderr.recv_timeout(grace).unwrap_or_default(),
        timed_out,
    })
}

/// Reads a pipe on a helper thread, keeping the first [`OUTPUT_MAX`] bytes.
fn collect(pipe: Option<impl Read + Send + 'static>) -> crossbeam_channel::Receiver<String> {
    let (tx, rx) = crossbeam_channel::bounded(1);
    let Some(mut pipe) = pipe else {
        let _ = tx.send(String::new());
        return rx;
    };
    let spawned = std::thread::Builder::new()
        .name("ferrite-plugin-pipe".into())
        .spawn(move || {
            let mut kept = Vec::new();
            let mut buf = [0u8; 8192];
            while let Ok(n) = pipe.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let room = OUTPUT_MAX.saturating_sub(kept.len());
                kept.extend_from_slice(&buf[..n.min(room)]);
            }
            let _ = tx.send(String::from_utf8_lossy(&kept).into_owned());
        });
    if let Err(err) = spawned {
        log::warn!("could not read a plugin program's output: {err}");
    }
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_are_capped_and_lists_are_sorted() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("b.txt"), "hello world").unwrap();
        std::fs::create_dir(tmp.path().join("a")).unwrap();
        assert_eq!(read(&tmp.path().join("b.txt"), Some(5)).unwrap(), "hello");
        assert_eq!(
            read(&tmp.path().join("b.txt"), None).unwrap(),
            "hello world"
        );
        assert!(read(&tmp.path().join("missing"), None).is_err());
        let entries = list(tmp.path()).unwrap();
        assert_eq!(
            entries,
            [
                ListEntry {
                    name: "a".into(),
                    dir: true,
                    size: entries[0].size
                },
                ListEntry {
                    name: "b.txt".into(),
                    dir: false,
                    size: 11
                },
            ]
        );
    }

    fn shell(script: &str) -> (&'static str, Vec<String>) {
        if cfg!(windows) {
            ("cmd", vec!["/C".into(), script.into()])
        } else {
            ("sh", vec!["-c".into(), script.into()])
        }
    }

    #[test]
    fn runs_programs_and_kills_them_after_the_limit() {
        let (program, args) = shell("echo hi");
        let out = run(program, &args, None, Duration::from_secs(10)).unwrap();
        assert_eq!(out.code, Some(0));
        assert_eq!(out.stdout.trim(), "hi");
        assert!(!out.timed_out);

        let (program, args) = if cfg!(windows) {
            (
                "powershell",
                vec![
                    "-NoProfile".into(),
                    "-Command".into(),
                    "Start-Sleep 30".into(),
                ],
            )
        } else {
            ("sleep", vec!["30".into()])
        };
        let start = Instant::now();
        let out = run(program, &args, None, Duration::from_millis(500)).unwrap();
        assert!(out.timed_out && out.code.is_none(), "{out:?}");
        assert!(start.elapsed() < Duration::from_secs(5));

        assert!(run("no-such-program-ferrite", &[], None, Duration::from_secs(1)).is_err());
    }
}
