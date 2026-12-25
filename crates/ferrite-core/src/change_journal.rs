//! The NTFS change journal: which folders changed on a drive since a saved
//! position. Reading it this way needs no administrator rights: Windows
//! leaves out the file names and gives only ids, and the ids of the parent
//! folders are all we need. Other systems have nothing like it, so there
//! every function answers `None`.

use std::path::{Path, PathBuf};

/// A position in one drive's journal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    /// The drive, as in `C:`.
    pub drive: String,
    /// The journal's id; a new journal gets a new one.
    pub journal: u64,
    /// The next record to read.
    pub next: i64,
}

/// More changed folders than this are not worth looking up one by one.
pub const MAX_FOLDERS: usize = 50_000;

/// The journal's current end on the drive holding `folder`. `None` if there
/// is no journal, or `folder` is reached through a link or another name, so
/// the journal's paths would not match it.
pub fn mark(folder: &Path) -> Option<Mark> {
    sys::mark(folder)
}

/// The folders in which something changed since `mark`. `None` if the
/// journal can't tell (it was reset, or has dropped records since then) or
/// if there are more than [`MAX_FOLDERS`].
pub fn changed_folders(mark: &Mark) -> Option<Vec<PathBuf>> {
    sys::changed_folders(mark)
}

#[cfg(not(windows))]
mod sys {
    use super::*;

    pub fn mark(_folder: &Path) -> Option<Mark> {
        None
    }

    pub fn changed_folders(_mark: &Mark) -> Option<Vec<PathBuf>> {
        None
    }
}

#[cfg(windows)]
mod sys {
    use super::*;
    use std::collections::HashSet;
    use std::ffi::OsString;
    use std::fs::File;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};

    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FileIdType,
        GetFinalPathNameByHandleW, OpenFileById,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{
        FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_UNPRIVILEGED_USN_JOURNAL, READ_USN_JOURNAL_DATA_V0,
        USN_JOURNAL_DATA_V0,
    };

    const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

    /// `C:` for `C:\...` or `\\?\C:\...`.
    fn drive_of(path: &str) -> Option<&str> {
        let path = path.strip_prefix(r"\\?\").unwrap_or(path);
        let drive = path.get(..2)?;
        let b = drive.as_bytes();
        (b[0].is_ascii_alphabetic() && b[1] == b':').then_some(drive)
    }

    /// The drive's root folder; opening it needs no special rights, unlike
    /// the drive itself.
    fn open_root(drive: &str) -> Option<File> {
        std::fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(SHARE_ALL)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(format!("{drive}\\"))
            .ok()
    }

    /// Runs a control code; the number of bytes written to `out`.
    fn control<I, O>(file: &File, code: u32, input: Option<&I>, out: &mut [O]) -> Option<usize> {
        let mut returned = 0;
        let (in_ptr, in_len) = input.map_or((std::ptr::null(), 0), |i| {
            (std::ptr::from_ref(i).cast(), size_of::<I>() as u32)
        });
        // SAFETY: both buffers are valid for the sizes given, and the
        // handle is open.
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle(),
                code,
                in_ptr,
                in_len,
                out.as_mut_ptr().cast(),
                size_of_val(out) as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(returned as usize)
    }

    fn query(root: &File) -> Option<USN_JOURNAL_DATA_V0> {
        let mut data = [USN_JOURNAL_DATA_V0::default()];
        control::<(), _>(root, FSCTL_QUERY_USN_JOURNAL, None, &mut data)?;
        Some(data[0])
    }

    pub fn mark(folder: &Path) -> Option<Mark> {
        let real = std::fs::canonicalize(folder).ok()?;
        let real = real.to_str()?.strip_prefix(r"\\?\")?;
        let given = folder.to_str()?;
        if !real
            .trim_end_matches('\\')
            .eq_ignore_ascii_case(given.trim_end_matches('\\'))
        {
            return None;
        }
        let drive = drive_of(real)?;
        let data = query(&open_root(drive)?)?;
        Some(Mark {
            drive: drive.to_owned(),
            journal: data.UsnJournalID,
            next: data.NextUsn,
        })
    }

    pub fn changed_folders(mark: &Mark) -> Option<Vec<PathBuf>> {
        let root = open_root(&mark.drive)?;
        let now = query(&root)?;
        if now.UsnJournalID != mark.journal || mark.next < now.FirstUsn || mark.next > now.NextUsn {
            return None;
        }
        let mut folders: HashSet<i64> = HashSet::new();
        let mut buf = vec![0u64; 32 * 1024];
        let mut at = mark.next;
        while at < now.NextUsn {
            let input = READ_USN_JOURNAL_DATA_V0 {
                StartUsn: at,
                ReasonMask: u32::MAX,
                UsnJournalID: mark.journal,
                ..Default::default()
            };
            let len = control(
                &root,
                FSCTL_READ_UNPRIVILEGED_USN_JOURNAL,
                Some(&input),
                &mut buf,
            )?;
            // SAFETY: the buffer is initialized and `len` bytes of it were
            // written; any bytes are valid as `u8`.
            let bytes = unsafe {
                std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), len.min(size_of_val(&*buf)))
            };
            let next = i64::from_le_bytes(bytes.get(..8)?.try_into().ok()?);
            parents(&bytes[8..], &mut folders)?;
            if folders.len() > MAX_FOLDERS {
                return None;
            }
            if next <= at {
                break;
            }
            at = next;
        }
        // A folder that can't be opened is gone; its own parent is listed.
        Some(
            folders
                .iter()
                .filter_map(|&id| path_of(&root, id))
                .collect(),
        )
    }

    /// Adds the parent folder id of each version 2 record.
    fn parents(mut records: &[u8], out: &mut HashSet<i64>) -> Option<()> {
        while !records.is_empty() {
            let len = u32::from_le_bytes(records.get(..4)?.try_into().ok()?) as usize;
            let major = u16::from_le_bytes(records.get(4..6)?.try_into().ok()?);
            if major != 2 || len < 24 {
                return None;
            }
            out.insert(i64::from_le_bytes(records.get(16..24)?.try_into().ok()?));
            records = records.get(len..)?;
        }
        Some(())
    }

    fn path_of(root: &File, id: i64) -> Option<PathBuf> {
        let descriptor = FILE_ID_DESCRIPTOR {
            dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
            Type: FileIdType,
            Anonymous: FILE_ID_DESCRIPTOR_0 { FileId: id },
        };
        // SAFETY: the root handle and the descriptor live through the call.
        let handle = unsafe {
            OpenFileById(
                root.as_raw_handle(),
                &descriptor,
                FILE_READ_ATTRIBUTES,
                SHARE_ALL,
                std::ptr::null(),
                FILE_FLAG_BACKUP_SEMANTICS,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        // SAFETY: we own the handle just opened; `File` closes it.
        let file = unsafe { File::from_raw_handle(handle) };
        let mut buf = vec![0u16; 1024];
        loop {
            // SAFETY: `buf` is valid for the length given.
            let len = unsafe {
                GetFinalPathNameByHandleW(
                    file.as_raw_handle(),
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    0,
                )
            } as usize;
            if len == 0 {
                return None;
            }
            if len > buf.len() {
                buf.resize(len + 1, 0);
                continue;
            }
            let path = OsString::from_wide(&buf[..len]);
            let text = path.to_string_lossy();
            return Some(PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text)));
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn finds_the_folders_that_changed() {
            let tmp = tempfile::tempdir().unwrap();
            let dir = std::fs::canonicalize(tmp.path()).unwrap();
            let dir = PathBuf::from(dir.to_str().unwrap().trim_start_matches(r"\\?\"));
            std::fs::create_dir_all(dir.join("quiet")).unwrap();
            std::fs::create_dir_all(dir.join("busy")).unwrap();
            // Drives without a journal (some CI machines) have no marks.
            let Some(before) = mark(&dir) else { return };
            std::fs::write(dir.join("busy/new.txt"), "x").unwrap();
            let changed = changed_folders(&before).unwrap();
            assert!(changed.contains(&dir.join("busy")), "{changed:?}");
            assert!(!changed.contains(&dir.join("quiet")));
            let wrong = Mark {
                journal: before.journal ^ 1,
                ..before
            };
            assert_eq!(changed_folders(&wrong), None);
        }

        #[test]
        fn drives_of_paths() {
            assert_eq!(drive_of(r"\\?\C:\x"), Some("C:"));
            assert_eq!(drive_of(r"d:\"), Some("d:"));
            assert_eq!(drive_of(r"\\server\share"), None);
        }
    }
}
