//! What the Properties popup shows: dates, sizes (also on disk), what's
//! inside a folder, attributes, and the app that opens a file. Everything
//! here reads the disk: call it off the UI thread.

use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::jobs::CancelToken;

/// File attributes Ferrite shows. `system` and `archive` exist only on
/// Windows; elsewhere `hidden` means a dotfile.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Attrs {
    pub readonly: bool,
    pub hidden: bool,
    pub system: bool,
    pub archive: bool,
}

/// Whether `hidden` can be changed in place (Windows); elsewhere it is
/// part of the name.
pub const HIDDEN_EDITABLE: bool = cfg!(windows);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info {
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_link: bool,
    /// Bytes (files only; see [`Contents`] for folders).
    pub size: u64,
    /// Space the file takes on disk (compressed or sparse files take less,
    /// small ones a whole cluster). Windows only.
    pub on_disk: Option<u64>,
    pub created: Option<SystemTime>,
    pub modified: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
    pub attrs: Attrs,
    /// The app that opens this kind of file (Windows).
    pub opens_with: Option<String>,
}

/// Reads `path`'s properties (not following a link at the end).
pub fn read(path: &Path) -> io::Result<Info> {
    let meta = std::fs::symlink_metadata(path)?;
    let is_link = meta.file_type().is_symlink();
    let target = if is_link {
        std::fs::metadata(path).unwrap_or(meta)
    } else {
        meta
    };
    let is_dir = target.is_dir();
    Ok(Info {
        path: path.to_path_buf(),
        is_dir,
        is_link,
        size: if is_dir { 0 } else { target.len() },
        on_disk: if is_dir { None } else { sys::on_disk(path) },
        created: target.created().ok(),
        modified: target.modified().ok(),
        accessed: target.accessed().ok(),
        attrs: sys::attrs(path, &target),
        opens_with: if is_dir { None } else { sys::opens_with(path) },
    })
}

/// What a folder holds, counted so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Contents {
    pub files: u64,
    pub folders: u64,
    pub bytes: u64,
}

/// Counts everything under `paths` (folders recursively, links not
/// followed), calling `progress` now and then. `None` when cancelled.
pub fn measure(
    paths: &[PathBuf],
    cancel: &CancelToken,
    mut progress: impl FnMut(&Contents),
) -> Option<Contents> {
    let mut total = Contents::default();
    let mut stack: Vec<PathBuf> = Vec::new();
    for path in paths {
        match std::fs::symlink_metadata(path) {
            Ok(m) if m.is_dir() => stack.push(path.clone()),
            Ok(m) => {
                total.files += 1;
                total.bytes += m.len();
            }
            Err(_) => {}
        }
    }
    let mut seen = 0u64;
    while let Some(dir) = stack.pop() {
        if cancel.is_cancelled() {
            return None;
        }
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in read.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                total.folders += 1;
                stack.push(entry.path());
            } else {
                total.files += 1;
                total.bytes += entry.metadata().map_or(0, |m| m.len());
            }
            seen += 1;
            if seen.is_multiple_of(2000) {
                progress(&total);
            }
        }
    }
    Some(total)
}

/// Sets read-only and (on Windows) hidden, keeping the other attributes.
pub fn set_attrs(path: &Path, readonly: bool, hidden: bool) -> io::Result<()> {
    sys::set_attrs(path, readonly, hidden)
}

#[cfg(windows)]
mod sys {
    use super::Attrs;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::MetadataExt;
    use std::path::Path;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY,
        FILE_ATTRIBUTE_SYSTEM, GetCompressedFileSizeW, GetDiskFreeSpaceW, GetFileAttributesW,
        INVALID_FILE_ATTRIBUTES, SetFileAttributesW,
    };

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain([0]).collect()
    }

    pub fn attrs(_path: &Path, meta: &std::fs::Metadata) -> Attrs {
        let a = meta.file_attributes();
        Attrs {
            readonly: a & FILE_ATTRIBUTE_READONLY != 0,
            hidden: a & FILE_ATTRIBUTE_HIDDEN != 0,
            system: a & FILE_ATTRIBUTE_SYSTEM != 0,
            archive: a & FILE_ATTRIBUTE_ARCHIVE != 0,
        }
    }

    pub fn set_attrs(path: &Path, readonly: bool, hidden: bool) -> io::Result<()> {
        let name = wide(path);
        // SAFETY: `name` is NUL-terminated.
        let current = unsafe { GetFileAttributesW(name.as_ptr()) };
        if current == INVALID_FILE_ATTRIBUTES {
            return Err(io::Error::last_os_error());
        }
        let mut next = current & !(FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN);
        if readonly {
            next |= FILE_ATTRIBUTE_READONLY;
        }
        if hidden {
            next |= FILE_ATTRIBUTE_HIDDEN;
        }
        // SAFETY: as above.
        if unsafe { SetFileAttributesW(name.as_ptr(), next) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn on_disk(path: &Path) -> Option<u64> {
        let name = wide(path);
        let mut high = 0u32;
        // SAFETY: `name` is NUL-terminated; `high` receives the upper half.
        let low = unsafe { GetCompressedFileSizeW(name.as_ptr(), &mut high) };
        if low == u32::MAX && io::Error::last_os_error().raw_os_error() != Some(0) {
            return None;
        }
        let bytes = (u64::from(high) << 32) | u64::from(low);
        let cluster = cluster_size(path).unwrap_or(4096);
        Some(bytes.div_ceil(cluster) * cluster)
    }

    fn cluster_size(path: &Path) -> Option<u64> {
        let root = path.ancestors().last()?;
        let root = wide(root);
        let (mut sectors, mut bytes, mut free, mut total) = (0u32, 0u32, 0u32, 0u32);
        // SAFETY: `root` is NUL-terminated; the outputs are valid u32s.
        let ok = unsafe {
            GetDiskFreeSpaceW(
                root.as_ptr(),
                &mut sectors,
                &mut bytes,
                &mut free,
                &mut total,
            )
        };
        (ok != 0).then(|| u64::from(sectors) * u64::from(bytes))
    }

    pub fn opens_with(path: &Path) -> Option<String> {
        use windows_sys::Win32::UI::Shell::{
            ASSOCF_NONE, ASSOCSTR_FRIENDLYAPPNAME, AssocQueryStringW,
        };
        let ext = path.extension()?;
        let ext: Vec<u16> = std::ffi::OsStr::new(".")
            .encode_wide()
            .chain(ext.encode_wide())
            .chain([0])
            .collect();
        let mut buf = vec![0u16; 512];
        let mut len = buf.len() as u32;
        // SAFETY: `ext` is NUL-terminated and `len` is `buf`'s size.
        let hr = unsafe {
            AssocQueryStringW(
                ASSOCF_NONE as _,
                ASSOCSTR_FRIENDLYAPPNAME,
                ext.as_ptr(),
                std::ptr::null(),
                buf.as_mut_ptr(),
                &mut len,
            )
        };
        if hr != 0 {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let name = String::from_utf16_lossy(&buf[..end]);
        (!name.is_empty()).then_some(name)
    }
}

#[cfg(not(windows))]
mod sys {
    use super::Attrs;
    use std::io;
    use std::path::Path;

    pub fn attrs(path: &Path, meta: &std::fs::Metadata) -> Attrs {
        Attrs {
            readonly: meta.permissions().readonly(),
            hidden: path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with('.')),
            system: false,
            archive: false,
        }
    }

    pub fn set_attrs(path: &Path, readonly: bool, _hidden: bool) -> io::Result<()> {
        let mut perms = std::fs::metadata(path)?.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(readonly);
        std::fs::set_permissions(path, perms)
    }

    pub fn on_disk(_path: &Path) -> Option<u64> {
        None
    }

    pub fn opens_with(_path: &Path) -> Option<String> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_files_and_folders_and_counts_contents() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("a/b")).unwrap();
        std::fs::write(tmp.path().join("a/one.txt"), [0u8; 100]).unwrap();
        std::fs::write(tmp.path().join("a/b/two.txt"), [0u8; 50]).unwrap();
        std::fs::write(tmp.path().join("top.txt"), [0u8; 7]).unwrap();

        let file = read(&tmp.path().join("top.txt")).unwrap();
        assert!(!file.is_dir && !file.is_link);
        assert_eq!(file.size, 7);
        assert!(file.modified.is_some());
        if cfg!(windows) {
            assert!(file.on_disk.is_some_and(|d| d >= 7 || d == 0));
        }
        let dir = read(&tmp.path().join("a")).unwrap();
        assert!(dir.is_dir);

        let all = measure(
            &[tmp.path().join("a"), tmp.path().join("top.txt")],
            &CancelToken::new(),
            |_| {},
        )
        .unwrap();
        assert_eq!(
            all,
            Contents {
                files: 3,
                folders: 1,
                bytes: 157
            }
        );
        let cancelled = CancelToken::new();
        cancelled.cancel();
        assert_eq!(measure(&[tmp.path().join("a")], &cancelled, |_| {}), None);
    }

    #[test]
    fn sets_read_only_and_hidden() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("f.txt");
        std::fs::write(&file, "x").unwrap();
        set_attrs(&file, true, HIDDEN_EDITABLE).unwrap();
        let info = read(&file).unwrap();
        assert!(info.attrs.readonly);
        assert_eq!(info.attrs.hidden, HIDDEN_EDITABLE);
        set_attrs(&file, false, false).unwrap();
        let info = read(&file).unwrap();
        assert!(!info.attrs.readonly && !info.attrs.hidden);
    }
}
