//! Hot reload: watches the config dir and hands changed files to the UI.
//! Files are read on the watcher's thread, never on the UI thread.

use std::path::{Path, PathBuf};

use crossbeam_channel::{Receiver, Sender};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};

/// Something in the config dir changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigEvent {
    /// A watched file was saved: its name and new text (`None` if it was
    /// deleted or could not be read).
    File { name: String, text: Option<String> },
    /// Something under `plugins/` changed.
    Plugins,
}

pub struct ConfigWatcher {
    rx: Receiver<ConfigEvent>,
    _watcher: RecommendedWatcher,
}

impl ConfigWatcher {
    /// Watches `dir` for changes to the files named in `names` and to the
    /// `plugins` folder inside it. `waker` runs after each event.
    pub fn start(
        dir: &Path,
        names: &[&str],
        waker: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let (tx, rx) = crossbeam_channel::unbounded();
        let names: Vec<String> = names.iter().map(|n| (*n).to_owned()).collect();
        let plugins = dir.join("plugins");
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                if let Ok(event) = event
                    && !event.kind.is_access()
                {
                    relay(&event.paths, &names, &plugins, &tx, &waker);
                }
            })
            .map_err(|e| e.to_string())?;
        watcher
            .watch(dir, RecursiveMode::Recursive)
            .map_err(|e| e.to_string())?;
        Ok(Self {
            rx,
            _watcher: watcher,
        })
    }

    pub fn try_recv(&self) -> Option<ConfigEvent> {
        self.rx.try_recv().ok()
    }

    /// For tests and tools, never the UI.
    pub fn recv_timeout(&self, timeout: std::time::Duration) -> Option<ConfigEvent> {
        self.rx.recv_timeout(timeout).ok()
    }
}

fn relay(
    paths: &[PathBuf],
    names: &[String],
    plugins: &Path,
    tx: &Sender<ConfigEvent>,
    waker: &(impl Fn() + ?Sized),
) {
    for path in paths {
        let event = if path.starts_with(plugins) {
            ConfigEvent::Plugins
        } else {
            let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                continue;
            };
            if !names.contains(&name) {
                continue;
            }
            ConfigEvent::File {
                text: std::fs::read_to_string(path).ok(),
                name,
            }
        };
        if tx.send(event).is_ok() {
            waker();
        }
    }
}

/// Writes `text` to `dir/name` unless that file exists (first-run defaults).
pub fn ensure_file(dir: &Path, name: &str, text: &str) -> std::io::Result<()> {
    let path = dir.join(name);
    if path.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    crate::config::write_atomic(&path, text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn reports_saved_files_and_plugin_changes() {
        let tmp = tempfile::tempdir().unwrap();
        ensure_file(tmp.path(), "theme.toml", "a").unwrap();
        ensure_file(tmp.path(), "theme.toml", "b").unwrap();
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("theme.toml")).unwrap(),
            "a"
        );
        std::fs::create_dir(tmp.path().join("plugins")).unwrap();

        let watcher = ConfigWatcher::start(tmp.path(), &["theme.toml"], || {}).unwrap();
        std::fs::write(tmp.path().join("other.txt"), "x").unwrap();
        std::fs::write(tmp.path().join("theme.toml"), "new").unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut saw_theme = false;
        while !saw_theme {
            assert!(Instant::now() < deadline, "no theme event");
            match watcher.recv_timeout(Duration::from_millis(200)) {
                Some(ConfigEvent::File { name, text }) => {
                    assert_eq!(name, "theme.toml");
                    saw_theme = text.as_deref() == Some("new");
                }
                // macOS (FSEvents) may still report creating `plugins/`.
                Some(ConfigEvent::Plugins) | None => {}
            }
        }
        while watcher.recv_timeout(Duration::from_millis(300)).is_some() {}
        std::fs::write(tmp.path().join("plugins/a.lua"), "--").unwrap();
        loop {
            assert!(Instant::now() < deadline, "no plugin event");
            if watcher.recv_timeout(Duration::from_millis(200)) == Some(ConfigEvent::Plugins) {
                break;
            }
        }
    }
}
