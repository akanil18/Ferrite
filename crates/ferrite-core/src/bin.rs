//! The system Recycle Bin / trash: list what is in it, restore items to
//! where they were, and (behind a confirmation in the UI) delete them for
//! good. Listing and restoring are supported on Windows and Linux; the
//! `trash` crate can't list the macOS trash. Every call here touches the
//! disk: run them off the UI thread.

use std::path::PathBuf;

/// One item in the trash.
#[derive(Clone, Debug)]
pub struct Item {
    pub name: String,
    /// Where it was deleted from.
    pub original_parent: PathBuf,
    /// Unix seconds.
    pub deleted: i64,
    /// Bytes for a file; `None` for a folder.
    pub size: Option<u64>,
    #[cfg(any(
        windows,
        all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        )
    ))]
    inner: trash::TrashItem,
}

impl Item {
    /// An item that is not really in the trash (for UI tests).
    #[doc(hidden)]
    pub fn fake(path: &std::path::Path, deleted: i64, size: Option<u64>) -> Self {
        let parent = path.parent().unwrap_or(path).to_path_buf();
        let name = path.file_name().unwrap_or_default().to_owned();
        Self {
            name: name.to_string_lossy().into_owned(),
            original_parent: parent.clone(),
            deleted,
            size,
            #[cfg(any(
                windows,
                all(
                    unix,
                    not(target_os = "macos"),
                    not(target_os = "ios"),
                    not(target_os = "android")
                )
            ))]
            inner: trash::TrashItem {
                id: path.as_os_str().to_owned(),
                name,
                original_parent: parent,
                time_deleted: deleted,
            },
        }
    }

    pub fn original_path(&self) -> PathBuf {
        self.original_parent.join(&self.name)
    }

    pub fn is_dir(&self) -> bool {
        self.size.is_none()
    }
}

/// True where the trash can be listed and restored from.
pub const SUPPORTED: bool = cfg!(any(
    windows,
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
));

/// Everything in the trash, most recently deleted first.
pub fn list() -> Result<Vec<Item>, String> {
    imp::list().map(|mut items| {
        items.sort_by(|a, b| b.deleted.cmp(&a.deleted).then_with(|| a.name.cmp(&b.name)));
        items
    })
}

/// Puts `items` back where they were. An item whose original place is
/// taken again is left in the trash; its path is returned in `Err`, after
/// the others are restored.
pub fn restore(items: Vec<Item>) -> Result<(), String> {
    imp::restore(items)
}

/// Deletes `items` for good.
pub fn purge(items: Vec<Item>) -> Result<(), String> {
    imp::purge(items)
}

#[cfg(any(
    windows,
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
mod imp {
    use super::Item;
    use trash::os_limited;

    pub fn list() -> Result<Vec<Item>, String> {
        let items = os_limited::list().map_err(|e| e.to_string())?;
        Ok(items
            .into_iter()
            .map(|inner| {
                let size = os_limited::metadata(&inner)
                    .ok()
                    .and_then(|m| m.size.size());
                Item {
                    name: inner.name.to_string_lossy().into_owned(),
                    original_parent: inner.original_parent.clone(),
                    deleted: inner.time_deleted,
                    size,
                    inner,
                }
            })
            .collect())
    }

    pub fn restore(items: Vec<Item>) -> Result<(), String> {
        let mut todo: Vec<trash::TrashItem> = items.into_iter().map(|i| i.inner).collect();
        let mut blocked: Vec<String> = Vec::new();
        loop {
            match os_limited::restore_all(todo) {
                Ok(()) => break,
                Err(trash::Error::RestoreCollision {
                    path,
                    remaining_items,
                }) => {
                    blocked.push(path.display().to_string());
                    todo = remaining_items
                        .into_iter()
                        .filter(|i| i.original_path() != path)
                        .collect();
                }
                Err(trash::Error::RestoreTwins { path, items }) => {
                    // Several deleted items came from one place: restore
                    // the newest, keep the rest in the trash.
                    blocked.push(path.display().to_string());
                    let newest = items
                        .iter()
                        .filter(|i| i.original_path() == path)
                        .max_by_key(|i| i.time_deleted)
                        .map(|i| i.id.clone());
                    todo = items
                        .into_iter()
                        .filter(|i| i.original_path() != path || Some(&i.id) == newest.as_ref())
                        .collect();
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        if blocked.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "Something is in the way, so these stay in the trash: {}",
                blocked.join(", ")
            ))
        }
    }

    pub fn purge(items: Vec<Item>) -> Result<(), String> {
        os_limited::purge_all(items.into_iter().map(|i| i.inner)).map_err(|e| e.to_string())
    }
}

#[cfg(not(any(
    windows,
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
)))]
mod imp {
    use super::Item;

    const NO: &str = "The trash can't be listed on this system";

    pub fn list() -> Result<Vec<Item>, String> {
        Err(NO.to_owned())
    }

    pub fn restore(_: Vec<Item>) -> Result<(), String> {
        Err(NO.to_owned())
    }

    pub fn purge(_: Vec<Item>) -> Result<(), String> {
        Err(NO.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Uses the real system trash: run by hand with `--ignored`.
    #[test]
    #[ignore]
    fn lists_and_restores_a_trashed_file() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("ferrite-bin-test.txt");
        std::fs::write(&file, "hello").unwrap();
        trash::delete(&file).unwrap();
        assert!(!file.exists());
        let items = list().unwrap();
        let item = items
            .into_iter()
            .find(|i| i.original_path() == file)
            .expect("listed");
        assert_eq!(item.size, Some(5));
        restore(vec![item]).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "hello");
    }
}
