//! Cloud files (OneDrive, Dropbox, Google Drive and other cloud-filter
//! providers on Windows). Their state is in the file attributes, which a
//! directory scan returns without touching the content. Reading an
//! online-only file's content downloads it, so previews, thumbnails and
//! checksums check [`is_online_only`] first and leave such files alone.

use std::path::Path;

/// Downloads its content when opened (online-only placeholder).
pub const RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
/// A placeholder that is fetched when opened (older providers).
pub const RECALL_ON_OPEN: u32 = 0x0004_0000;
/// Content is not available right away.
pub const OFFLINE: u32 = 0x0000_1000;
/// "Always keep on this device".
pub const PINNED: u32 = 0x0008_0000;
/// "Free up space": the provider may drop the local copy.
pub const UNPINNED: u32 = 0x0010_0000;

/// Where a file's content is, as far as its provider says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Cloud {
    /// A normal file (or not managed by a cloud provider).
    #[default]
    None,
    /// Only in the cloud: opening it downloads it.
    OnlineOnly,
    /// Kept on this device ("Always keep on this device").
    Pinned,
}

impl Cloud {
    /// The state from Windows file attributes.
    pub fn from_attributes(attributes: u32) -> Self {
        if attributes & (RECALL_ON_DATA_ACCESS | RECALL_ON_OPEN | OFFLINE) != 0 {
            Cloud::OnlineOnly
        } else if attributes & PINNED != 0 {
            Cloud::Pinned
        } else {
            Cloud::None
        }
    }

    /// Short text for tooltips and the preview pane.
    pub fn label(self) -> Option<&'static str> {
        match self {
            Cloud::None => None,
            Cloud::OnlineOnly => Some("Online-only: open it to download"),
            Cloud::Pinned => Some("Always kept on this device"),
        }
    }
}

/// The file's attributes without reading its content (0 elsewhere).
pub fn attributes(path: &Path) -> u32 {
    imp::attributes(path)
}

/// Whether reading `path` would download it.
pub fn is_online_only(path: &Path) -> bool {
    Cloud::from_attributes(attributes(path)) == Cloud::OnlineOnly
}

/// "Always keep on this device" (`keep`) or "Free up space" (`!keep`) for
/// `path`; the provider then downloads it or drops the local copy. Folders
/// pass the choice on to what is inside them (the provider does that).
pub fn set_pinned(path: &Path, keep: bool) -> std::io::Result<()> {
    imp::set_pinned(path, keep)
}

/// Attributes after choosing keep (`true`) or free up space (`false`).
pub fn pinned_attributes(current: u32, keep: bool) -> u32 {
    let cleared = current & !(PINNED | UNPINNED);
    if keep {
        cleared | PINNED
    } else {
        cleared | UNPINNED
    }
}

#[cfg(windows)]
mod imp {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::MetadataExt;
    use std::path::Path;

    use windows_sys::Win32::Storage::FileSystem::{
        GetFileAttributesW, INVALID_FILE_ATTRIBUTES, SetFileAttributesW,
    };

    pub fn attributes(path: &Path) -> u32 {
        path.symlink_metadata().map_or(0, |m| m.file_attributes())
    }

    pub fn set_pinned(path: &Path, keep: bool) -> std::io::Result<()> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: `wide` is NUL-terminated.
        let current = unsafe { GetFileAttributesW(wide.as_ptr()) };
        if current == INVALID_FILE_ATTRIBUTES {
            return Err(std::io::Error::last_os_error());
        }
        let next = super::pinned_attributes(current, keep);
        // SAFETY: `wide` is NUL-terminated.
        if unsafe { SetFileAttributesW(wide.as_ptr(), next) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod imp {
    use std::path::Path;

    pub fn attributes(_: &Path) -> u32 {
        0
    }

    pub fn set_pinned(_: &Path, _: bool) -> std::io::Result<()> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "cloud files are a Windows feature",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_come_from_attributes() {
        assert_eq!(Cloud::from_attributes(0x20), Cloud::None);
        assert_eq!(
            Cloud::from_attributes(RECALL_ON_DATA_ACCESS | UNPINNED),
            Cloud::OnlineOnly
        );
        assert_eq!(Cloud::from_attributes(OFFLINE), Cloud::OnlineOnly);
        assert_eq!(Cloud::from_attributes(PINNED | 0x20), Cloud::Pinned);
    }

    #[test]
    fn pinning_swaps_the_two_flags_and_keeps_the_rest() {
        let a = 0x20 | UNPINNED;
        assert_eq!(pinned_attributes(a, true), 0x20 | PINNED);
        assert_eq!(pinned_attributes(0x20 | PINNED, false), 0x20 | UNPINNED);
    }

    #[test]
    fn ordinary_files_are_not_online_only() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("a.txt");
        std::fs::write(&file, "x").unwrap();
        assert!(!is_online_only(&file));
    }
}
