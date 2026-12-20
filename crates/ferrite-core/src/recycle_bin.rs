//! Fast delete to the Recycle Bin on NTFS (Windows).
//!
//! The shell recycles a folder file by file, which takes minutes for big
//! folders. On a fixed NTFS drive the bin is a folder,
//! `X:\$Recycle.Bin\<user SID>`: a recycled item is the item itself renamed
//! to `$R<6 chars><ext>` there, next to a `$I<same>` record of its original
//! path, size and deletion time. Doing that directly is one rename, however
//! big the folder, and Explorer lists, restores and empties the result as
//! usual. The fast path is only taken when it gives exactly what the shell
//! would; otherwise callers fall back to the shell.

use std::path::{Path, PathBuf};

/// Where an item went, for undo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recycled {
    /// The item, renamed into the bin.
    pub item: PathBuf,
    /// Its `$I` record.
    pub record: PathBuf,
}

/// Seconds between 1601-01-01 (FILETIME's start) and 1970-01-01.
const FILETIME_UNIX_OFFSET: u64 = 11_644_473_600;

/// A `$I` record, version 2: version, size, deletion time (FILETIME), the
/// path length in characters including the NUL, then the path in UTF-16.
pub fn info_record(original: &Path, size: u64, deleted_unix_secs: u64) -> Vec<u8> {
    let filetime = (deleted_unix_secs + FILETIME_UNIX_OFFSET) * 10_000_000;
    let path: Vec<u16> = original
        .to_string_lossy()
        .encode_utf16()
        .chain([0])
        .collect();
    let mut out = Vec::with_capacity(28 + path.len() * 2);
    out.extend_from_slice(&2u64.to_le_bytes());
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&filetime.to_le_bytes());
    out.extend_from_slice(&(path.len() as u32).to_le_bytes());
    for unit in path {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

/// Reads a version 2 `$I` record: (original path, size, deleted at as unix
/// seconds).
pub fn parse_info_record(bytes: &[u8]) -> Option<(PathBuf, u64, u64)> {
    let u64_at = |at: usize| Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?));
    if u64_at(0)? != 2 {
        return None;
    }
    let size = u64_at(8)?;
    let deleted = (u64_at(16)? / 10_000_000).checked_sub(FILETIME_UNIX_OFFSET)?;
    let chars = u32::from_le_bytes(bytes.get(24..28)?.try_into().ok()?) as usize;
    let units: Vec<u16> = bytes
        .get(28..28 + chars * 2)?
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .take_while(|&u| u != 0)
        .collect();
    Some((
        PathBuf::from(String::from_utf16(&units).ok()?),
        size,
        deleted,
    ))
}

/// The `$R` and `$I` names for `name` with the random part `id`: the
/// extension is kept, as the shell does.
pub fn bin_names(name: &str, id: &str) -> (String, String) {
    let ext = match name.rfind('.') {
        Some(i) if i > 0 => &name[i..],
        _ => "",
    };
    (format!("$R{id}{ext}"), format!("$I{id}{ext}"))
}

/// Six random characters from what the shell uses (A-Z, 0-9).
fn random_id(seed: u64) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    // xorshift: enough to avoid clashes, retried on collision anyway.
    let mut x = seed | 1;
    (0..6)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            CHARS[(x % CHARS.len() as u64) as usize] as char
        })
        .collect()
}

/// Items this session put in the bin (original path -> where they went),
/// so undo can rename them straight back.
fn recycled() -> &'static std::sync::Mutex<std::collections::HashMap<PathBuf, Recycled>> {
    static MAP: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<PathBuf, Recycled>>,
    > = std::sync::OnceLock::new();
    MAP.get_or_init(Default::default)
}

/// Moves `path` to the Recycle Bin directly when that is exactly what the
/// shell would do. `Ok(false)` means it didn't apply (use the shell).
pub fn recycle(path: &Path) -> std::io::Result<bool> {
    let Some((bin, max_bytes)) = sys::fast_bin_for(path) else {
        return Ok(false);
    };
    let Some(size) = sys::size_within(path, max_bytes) else {
        return Ok(false); // too big for the bin: the shell decides
    };
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let record_bytes = info_record(path, size, now.as_secs());
    let mut seed = now.as_nanos() as u64 ^ std::process::id() as u64;
    for _ in 0..16 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let (r, i) = bin_names(&name, &random_id(seed));
        let (item, record) = (bin.join(r), bin.join(i));
        if item.symlink_metadata().is_ok() {
            continue;
        }
        let written = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&record)
            .and_then(|mut f| std::io::Write::write_all(&mut f, &record_bytes));
        if written.is_err() {
            let _ = std::fs::remove_file(&record);
            continue;
        }
        if std::fs::rename(path, &item).is_err() {
            // In use, or something unusual: let the shell try and report.
            let _ = std::fs::remove_file(&record);
            return Ok(false);
        }
        let entry = Recycled { item, record };
        recycled().lock().unwrap().insert(path.to_path_buf(), entry);
        return Ok(true);
    }
    Ok(false)
}

/// Puts back an item [`recycle`] moved, if it is still in the bin.
/// `Ok(false)` means this session didn't recycle it (ask the shell).
pub fn restore(path: &Path) -> std::io::Result<bool> {
    let Some(entry) = recycled().lock().unwrap().remove(path) else {
        return Ok(false);
    };
    if entry.item.symlink_metadata().is_err() {
        return Ok(false); // emptied or restored from Explorer meanwhile
    }
    if path.symlink_metadata().is_ok() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("{} already exists", path.display()),
        ));
    }
    std::fs::rename(&entry.item, path)?;
    let _ = std::fs::remove_file(&entry.record);
    Ok(true)
}

#[cfg(windows)]
mod sys {
    use super::*;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows_sys::Win32::Storage::FileSystem::{
        GetDriveTypeW, GetVolumeInformationW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
    };
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows_sys::Win32::System::WindowsProgramming::DRIVE_FIXED;

    const REPARSE_POINT: u32 = 0x400;
    const OFFLINE: u32 = 0x1000;
    const RECALL_ON_OPEN: u32 = 0x4_0000;
    const PINNED: u32 = 0x8_0000;
    const UNPINNED: u32 = 0x10_0000;
    const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    /// Links, and files a cloud provider (OneDrive) manages: moving those
    /// out of the synced folder could leave a placeholder without data.
    const NOT_FAST: u32 =
        REPARSE_POINT | OFFLINE | RECALL_ON_OPEN | PINNED | UNPINNED | RECALL_ON_DATA_ACCESS;

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain([0]).collect()
    }

    fn from_wide(buf: &[u16]) -> String {
        let end = buf.iter().position(|&u| u == 0).unwrap_or(buf.len());
        std::ffi::OsString::from_wide(&buf[..end])
            .to_string_lossy()
            .into_owned()
    }

    fn attributes(path: &Path) -> Option<u32> {
        path.symlink_metadata().ok().map(|m| m.file_attributes())
    }

    /// The current user's SID as text (S-1-5-21-...).
    fn user_sid() -> Option<String> {
        // SAFETY: the token handle is closed and the string freed below;
        // the buffer is as big as GetTokenInformation asks for.
        unsafe {
            let mut token: HANDLE = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return None;
            }
            let mut len = 0u32;
            GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut len);
            let mut buf = vec![0u64; (len as usize).div_ceil(8)];
            let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), len, &mut len);
            CloseHandle(token);
            if ok == 0 {
                return None;
            }
            let user = &*(buf.as_ptr() as *const TOKEN_USER);
            let mut text: *mut u16 = std::ptr::null_mut();
            if ConvertSidToStringSidW(user.User.Sid, &mut text) == 0 {
                return None;
            }
            let len = (0..).take_while(|&i| *text.add(i) != 0).count();
            let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text.cast());
            Some(sid)
        }
    }

    /// A DWORD under the volume's Recycle Bin settings.
    fn bin_setting(volume_guid: &str, value: &str) -> Option<u32> {
        let key = format!(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\BitBucket\\Volume\\{volume_guid}"
        );
        let (key, value) = (wide(key.as_ref()), wide(value.as_ref()));
        let mut data = 0u32;
        let mut size = 4u32;
        // SAFETY: NUL-terminated strings; `data` holds a DWORD.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut data as *mut u32).cast(),
                &mut size,
            )
        };
        (status == 0).then_some(data)
    }

    /// The bin folder for `path` and the bin's size limit in bytes, when
    /// the fast path applies: a plain item (no link, nothing cloud-managed)
    /// on a fixed NTFS drive with a drive letter, whose bin exists for this
    /// user and isn't turned off.
    pub fn fast_bin_for(path: &Path) -> Option<(PathBuf, u64)> {
        if !path.is_absolute() || path.to_string_lossy().starts_with(r"\\") {
            return None;
        }
        if attributes(path)? & NOT_FAST != 0 || attributes(path.parent()?)? & NOT_FAST != 0 {
            return None;
        }
        let file = wide(path.as_os_str());
        let mut root = [0u16; 261];
        // SAFETY: NUL-terminated input; output buffer of the given length.
        let ok = unsafe { GetVolumePathNameW(file.as_ptr(), root.as_mut_ptr(), root.len() as u32) };
        let root_text = from_wide(&root);
        let is_drive = root_text.len() == 3 && root_text.ends_with(":\\");
        if ok == 0 || !is_drive {
            return None;
        }
        // SAFETY: `root` is NUL-terminated; buffers have the given lengths.
        unsafe {
            if GetDriveTypeW(root.as_ptr()) != DRIVE_FIXED {
                return None;
            }
            let mut fs = [0u16; 32];
            let ok = GetVolumeInformationW(
                root.as_ptr(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                fs.as_mut_ptr(),
                fs.len() as u32,
            );
            if ok == 0 || from_wide(&fs) != "NTFS" {
                return None;
            }
        }
        let mut volume = [0u16; 64];
        // SAFETY: as above.
        let ok = unsafe {
            GetVolumeNameForVolumeMountPointW(
                root.as_ptr(),
                volume.as_mut_ptr(),
                volume.len() as u32,
            )
        };
        let volume = from_wide(&volume);
        let guid = volume.find('{').zip(volume.find('}'));
        let (Some((start, end)), true) = (guid, ok != 0) else {
            return None;
        };
        let guid = &volume[start..=end];
        if bin_setting(guid, "NukeOnDelete")? != 0 {
            return None;
        }
        let max_bytes = u64::from(bin_setting(guid, "MaxCapacity")?) * 1024 * 1024;
        let bin = PathBuf::from(root_text)
            .join("$Recycle.Bin")
            .join(user_sid()?);
        bin.is_dir().then_some((bin, max_bytes))
    }

    /// The item's size if it is at most `max` bytes (folders are summed
    /// without following links). None when bigger, or when something
    /// inside is cloud-managed.
    pub fn size_within(path: &Path, max: u64) -> Option<u64> {
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_dir() {
            return (meta.len() <= max).then_some(meta.len());
        }
        let mut total = 0u64;
        let mut stack = vec![path.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).ok()?.flatten() {
                let meta = entry.metadata().ok()?;
                if meta.file_attributes() & NOT_FAST != 0 {
                    return None;
                }
                if meta.is_dir() {
                    stack.push(entry.path());
                } else {
                    total += meta.len();
                    if total > max {
                        return None;
                    }
                }
            }
        }
        Some(total)
    }
}

#[cfg(not(windows))]
mod sys {
    use super::*;

    pub fn fast_bin_for(_: &Path) -> Option<(PathBuf, u64)> {
        None
    }

    pub fn size_within(_: &Path, _: u64) -> Option<u64> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_records_round_trip() {
        let path = Path::new("C:\\Users\\me\\Zoë's files\\report.pdf");
        let bytes = info_record(path, 123_456, 1_766_000_000);
        assert_eq!(&bytes[..8], &2u64.to_le_bytes());
        assert_eq!(
            parse_info_record(&bytes),
            Some((path.to_path_buf(), 123_456, 1_766_000_000))
        );
        assert_eq!(parse_info_record(&bytes[..20]), None);
        let mut v1 = bytes.clone();
        v1[0] = 1;
        assert_eq!(parse_info_record(&v1), None);
    }

    #[test]
    fn names_keep_the_extension() {
        assert_eq!(
            bin_names("report.final.pdf", "AB12CD"),
            ("$RAB12CD.pdf".to_owned(), "$IAB12CD.pdf".to_owned())
        );
        assert_eq!(
            bin_names("Makefile", "X"),
            ("$RX".to_owned(), "$IX".to_owned())
        );
        assert_eq!(bin_names(".env", "X"), ("$RX".to_owned(), "$IX".to_owned()));
        let id = random_id(42);
        assert_eq!(id.len(), 6);
        assert!(
            id.chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        );
        assert_ne!(random_id(1), random_id(2));
    }

    #[test]
    fn restore_only_puts_back_what_this_session_recycled() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(!restore(&tmp.path().join("never-recycled")).unwrap());
    }

    #[test]
    #[cfg(windows)]
    #[ignore = "uses the real Recycle Bin; run with --release -- --ignored --nocapture"]
    fn recycles_20k_files_fast_and_the_shell_restores_them() {
        use crate::ops::{SystemTrash, TrashBackend};
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("ferrite-recycle-test.data");
        for d in 0..20 {
            let dir = folder.join(format!("d{d}"));
            std::fs::create_dir_all(&dir).unwrap();
            for f in 0..1000 {
                std::fs::write(dir.join(format!("f{f}.txt")), b"x").unwrap();
            }
        }
        let count = || {
            (0..20)
                .map(|d| {
                    std::fs::read_dir(folder.join(format!("d{d}")))
                        .unwrap()
                        .count()
                })
                .sum::<usize>()
        };
        assert_eq!(count(), 20_000);

        let t = std::time::Instant::now();
        let (_, max) = sys::fast_bin_for(&folder).expect("fast path applies here");
        let checks = t.elapsed();
        let t = std::time::Instant::now();
        sys::size_within(&folder, max).unwrap();
        let sizing = t.elapsed();
        let start = std::time::Instant::now();
        SystemTrash.trash(&folder).unwrap();
        let took = start.elapsed();
        assert!(
            recycled().lock().unwrap().contains_key(&folder),
            "fast path used"
        );
        println!("recycled 20,000 files in {took:?} (checks {checks:?}, size walk {sizing:?})");
        assert!(!folder.exists());

        // The shell (what Explorer uses) sees it where it came from...
        let item = trash::os_limited::list()
            .unwrap()
            .into_iter()
            .find(|i| i.name == "ferrite-recycle-test.data" && i.original_parent == tmp.path())
            .expect("listed by the shell");
        // ...and restores it.
        trash::os_limited::restore_all([item]).unwrap();
        assert_eq!(count(), 20_000);

        // Undo from Ferrite renames it straight back.
        SystemTrash.trash(&folder).unwrap();
        assert!(!folder.exists());
        SystemTrash.restore(&folder).unwrap();
        assert_eq!(count(), 20_000);

        // For comparison: the shell's own recycle of the same folder.
        let start = std::time::Instant::now();
        trash::delete(&folder).unwrap();
        let shell = start.elapsed();
        let item = trash::os_limited::list()
            .unwrap()
            .into_iter()
            .find(|i| i.name == "ferrite-recycle-test.data" && i.original_parent == tmp.path())
            .unwrap();
        trash::os_limited::restore_all([item]).unwrap();
        assert_eq!(count(), 20_000);
        println!("the shell took {shell:?}");
        // Checked last, so a slow run still leaves nothing in the bin.
        // (Antivirus scanning of the bin can add ~30 µs per file.)
        assert!(took < shell / 5, "fast path {took:?} vs shell {shell:?}");
    }
}
