//! A trash folder that keeps items under their own names (as Finder shows
//! them) and remembers where each came from, so undo can put it back.
//!
//! macOS uses this for `~/.Trash`: the `trash` crate can move items there
//! but can't list or restore them. Items on other volumes still go through
//! the `trash` crate (their trash is per volume) and can't be restored.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub struct NamedTrash {
    dir: PathBuf,
    /// Original path → trashed paths, oldest first.
    moved: Mutex<HashMap<PathBuf, Vec<PathBuf>>>,
}

impl NamedTrash {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            moved: Mutex::new(HashMap::new()),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// A free name in the trash: `name`, then `name 2`, `name 3`, ... (the
    /// number goes before the extension, the way Finder does it).
    fn free_name(&self, name: &str) -> PathBuf {
        let first = self.dir.join(name);
        if fs::symlink_metadata(&first).is_err() {
            return first;
        }
        let (stem, ext) = match name.rfind('.') {
            Some(i) if i > 0 => (&name[..i], &name[i..]),
            _ => (name, ""),
        };
        (2..)
            .map(|n| self.dir.join(format!("{stem} {n}{ext}")))
            .find(|p| fs::symlink_metadata(p).is_err())
            .unwrap_or(first)
    }

    /// Moves `path` into the trash folder (a rename, so it must be on the
    /// same volume).
    pub fn trash(&self, path: &Path) -> io::Result<()> {
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?
            .to_string_lossy()
            .into_owned();
        fs::create_dir_all(&self.dir)?;
        let target = self.free_name(&name);
        fs::rename(path, &target)?;
        self.moved
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(path.to_path_buf())
            .or_default()
            .push(target);
        Ok(())
    }

    /// Whether this trash moved something from `path` (and can restore it).
    pub fn holds(&self, path: &Path) -> bool {
        self.moved
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(path)
            .is_some_and(|v| !v.is_empty())
    }

    /// Moves the last item trashed from `path` back.
    pub fn restore(&self, path: &Path) -> io::Result<()> {
        if fs::symlink_metadata(path).is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "something is in the way",
            ));
        }
        let mut moved = self.moved.lock().unwrap_or_else(|e| e.into_inner());
        let trashed = moved
            .get(path)
            .and_then(|v| v.last().cloned())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "not found in the trash"))?;
        if fs::symlink_metadata(&trashed).is_err() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "it is no longer in the trash (emptied or moved)",
            ));
        }
        fs::rename(&trashed, path)?;
        if let Some(v) = moved.get_mut(path) {
            v.pop();
            if v.is_empty() {
                moved.remove(path);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_keep_their_names_and_come_back() {
        let tmp = tempfile::tempdir().unwrap();
        let trash = NamedTrash::new(tmp.path().join("Trash"));
        let a = tmp.path().join("a/notes.txt");
        let b = tmp.path().join("b/notes.txt");
        for p in [&a, &b] {
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, p.to_string_lossy().as_bytes()).unwrap();
        }
        trash.trash(&a).unwrap();
        trash.trash(&b).unwrap();
        assert!(trash.dir().join("notes.txt").exists());
        assert!(trash.dir().join("notes 2.txt").exists());
        assert!(trash.holds(&a));
        trash.restore(&b).unwrap();
        trash.restore(&a).unwrap();
        assert_eq!(fs::read_to_string(&a).unwrap(), a.to_string_lossy());
        assert_eq!(fs::read_to_string(&b).unwrap(), b.to_string_lossy());
        assert!(!trash.holds(&a));
    }

    #[test]
    fn restore_explains_what_went_wrong() {
        let tmp = tempfile::tempdir().unwrap();
        let trash = NamedTrash::new(tmp.path().join("Trash"));
        let a = tmp.path().join("a.txt");
        fs::write(&a, "x").unwrap();
        assert_eq!(
            trash.restore(&a).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        trash.trash(&a).unwrap();
        fs::remove_file(trash.dir().join("a.txt")).unwrap(); // emptied
        let err = trash.restore(&a).unwrap_err();
        assert!(err.to_string().contains("no longer in the trash"));
        // Folders keep their names too.
        let d = tmp.path().join("dir");
        fs::create_dir(&d).unwrap();
        trash.trash(&d).unwrap();
        assert!(trash.dir().join("dir").is_dir());
        trash.restore(&d).unwrap();
        assert!(d.is_dir());
    }
}

/// Whether `path` sits on the same volume as `dir` (so a rename can move
/// it there).
#[cfg(unix)]
pub fn same_volume(path: &Path, dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let device = |p: &Path| fs::symlink_metadata(p).map(|m| m.dev()).ok();
    let parent = path.parent().unwrap_or(path);
    let base = dir.ancestors().find(|a| a.exists()).unwrap_or(dir);
    matches!((device(parent), device(base)), (Some(a), Some(b)) if a == b)
}

/// `~/.Trash`, shared by every operation in this process (macOS).
#[cfg(target_os = "macos")]
pub fn home_trash() -> Option<&'static NamedTrash> {
    static TRASH: std::sync::OnceLock<Option<NamedTrash>> = std::sync::OnceLock::new();
    TRASH
        .get_or_init(|| {
            std::env::var_os("HOME").map(|h| NamedTrash::new(PathBuf::from(h).join(".Trash")))
        })
        .as_ref()
}

#[cfg(all(test, unix))]
mod unix_tests {
    use super::*;

    #[test]
    fn same_volume_sees_a_temp_folder_as_one_volume() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("f");
        fs::write(&file, "x").unwrap();
        assert!(same_volume(&file, &tmp.path().join("not-yet/Trash")));
    }
}
