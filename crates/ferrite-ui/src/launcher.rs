//! Opens files with other apps on short-lived threads (the shell can block
//! on slow handlers or dialogs), reporting back through a channel.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crossbeam_channel::{Receiver, Sender, unbounded};
use ferrite_core::jobs::CancelToken;
use ferrite_core::opener::{self, Launch, Launched};
use ferrite_core::remote;

/// Most files one request opens: more is almost always a mistake.
pub const MAX_AT_ONCE: usize = 15;

type Run = dyn Fn(Launch, &std::path::Path) -> Result<Launched, String> + Send + Sync;

/// What came back from a launch.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// A folder shortcut: go there.
    Folder(PathBuf),
    Failed {
        path: PathBuf,
        error: String,
    },
}

/// `path` itself, or a copy on this computer of a file on a server.
fn local_copy(path: &std::path::Path) -> Result<PathBuf, String> {
    if !remote::is_remote(path) {
        return Ok(path.to_path_buf());
    }
    remote::TempCopy::fetch(path, None, &CancelToken::new())
        .and_then(remote::TempCopy::keep)
        .map_err(|e| e.to_string())
}

pub struct Launcher {
    run: Arc<Run>,
    waker: Arc<dyn Fn() + Send + Sync>,
    tx: Sender<Outcome>,
    rx: Receiver<Outcome>,
    /// Test builds record requests here instead of starting apps.
    pub log: Arc<Mutex<Vec<(Launch, PathBuf)>>>,
    /// Test builds record path bar commands here.
    pub commands: Arc<Mutex<Vec<(String, PathBuf)>>>,
}

impl Launcher {
    /// Hands files to the system. Test builds only record what they would
    /// have opened (and treat names ending in `.dir.lnk` as folder links).
    pub fn new(waker: Arc<dyn Fn() + Send + Sync>) -> Self {
        let log: Arc<Mutex<Vec<(Launch, PathBuf)>>> = Arc::default();
        let run: Arc<Run> = if cfg!(test) {
            let log = log.clone();
            Arc::new(move |how, path: &std::path::Path| {
                log.lock().unwrap().push((how, path.to_path_buf()));
                let name = path.to_string_lossy();
                Ok(match name.strip_suffix(".dir.lnk") {
                    Some(dir) => Launched::Folder(PathBuf::from(dir)),
                    None => Launched::Started,
                })
            })
        } else {
            Arc::new(opener::launch)
        };
        let (tx, rx) = unbounded();
        Self {
            run,
            waker,
            tx,
            rx,
            log,
            commands: Arc::default(),
        }
    }

    /// Starts `how` for each path (at most [`MAX_AT_ONCE`]). Returns how
    /// many were left out.
    pub fn launch(&self, how: Launch, paths: Vec<PathBuf>) -> usize {
        let skipped = paths.len().saturating_sub(MAX_AT_ONCE);
        for path in paths.into_iter().take(MAX_AT_ONCE) {
            let (run, tx, waker) = (self.run.clone(), self.tx.clone(), self.waker.clone());
            let job = move || {
                let outcome = match local_copy(&path).and_then(|p| run(how, &p)) {
                    Ok(Launched::Started) => return,
                    Ok(Launched::Folder(dir)) => Outcome::Folder(dir),
                    Err(error) => Outcome::Failed { path, error },
                };
                let _ = tx.send(outcome);
                waker();
            };
            if cfg!(test) {
                job();
            } else if let Err(e) = std::thread::Builder::new()
                .name("ferrite-launch".into())
                .spawn(job)
            {
                log::warn!("could not start a launch thread: {e}");
            }
        }
        skipped
    }

    /// Starts `command` (typed in the path bar) in `dir` on a short-lived
    /// thread: finding the program reads the disk. Test builds only log it.
    pub fn run_command(&self, command: String, dir: PathBuf) {
        if cfg!(test) {
            self.commands.lock().unwrap().push((command, dir));
            return;
        }
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        let job = move || {
            if let Err(error) = ferrite_core::places::run(&command, &dir) {
                let _ = tx.send(Outcome::Failed {
                    path: PathBuf::from(command),
                    error,
                });
                waker();
            }
        };
        if let Err(e) = std::thread::Builder::new()
            .name("ferrite-run".into())
            .spawn(job)
        {
            log::warn!("could not start a run thread: {e}");
        }
    }

    pub fn try_recv(&self) -> Option<Outcome> {
        self.rx.try_recv().ok()
    }
}
