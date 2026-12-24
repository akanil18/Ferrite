//! Reads where a Windows shortcut (`.lnk`) points, so folder shortcuts can
//! open inside Ferrite. Only the target path is read (format: MS-SHLLINK,
//! the LinkInfo structure); everything else in the file is skipped.

use std::path::PathBuf;

const HEADER_SIZE: usize = 0x4C;
const HAS_ID_LIST: u32 = 0x1;
const HAS_LINK_INFO: u32 = 0x2;
const VOLUME_ID_AND_LOCAL_BASE_PATH: u32 = 0x1;
const NETWORK_LINK_AND_PATH_SUFFIX: u32 = 0x2;
const IS_UNICODE: u32 = 0x80;
const ENV_BLOCK: u32 = 0xA000_0001;
/// {20D04FE0-3AEA-1069-A2D8-08002B30309D}, This PC, as stored on disk.
const MY_COMPUTER: [u8; 16] = [
    0xE0, 0x4F, 0xD0, 0x20, 0xEA, 0x3A, 0x69, 0x10, 0xA2, 0xD8, 0x08, 0x00, 0x2B, 0x30, 0x30, 0x9D,
];
/// {59031A47-3F72-44A7-89C5-5595FE6B30EE}, the user's own folder.
const USERS_FILES: [u8; 16] = [
    0x47, 0x1A, 0x03, 0x59, 0x72, 0x3F, 0xA7, 0x44, 0x89, 0xC5, 0x55, 0x95, 0xFE, 0x6B, 0x30, 0xEE,
];

/// {00021401-0000-0000-C000-000000000046}, the shell link class.
const LINK_CLSID: [u8; 16] = [
    0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46,
];

/// A minimal shortcut to `target` (a local path): the header, the shell's
/// item ID list when given (Windows resolves links through it), and a
/// LinkInfo block with the path in both ANSI and UTF-16.
pub fn write(target: &std::path::Path, is_dir: bool, id_list: Option<&[u8]>) -> Vec<u8> {
    let path = target.to_string_lossy().replace('/', "\\");
    let ansi: Vec<u8> = path
        .chars()
        .map(|c| if c.is_ascii() { c as u8 } else { b'?' })
        .chain([0])
        .collect();
    let wide: Vec<u8> = path
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    let mut out = Vec::new();
    let u32le = |out: &mut Vec<u8>, v: u32| out.extend_from_slice(&v.to_le_bytes());
    u32le(&mut out, HEADER_SIZE as u32);
    out.extend_from_slice(&LINK_CLSID);
    let id_flag = if id_list.is_some() { HAS_ID_LIST } else { 0 };
    u32le(&mut out, id_flag | HAS_LINK_INFO | IS_UNICODE);
    u32le(&mut out, if is_dir { 0x10 } else { 0x20 });
    out.resize(out.len() + 24 + 4 + 4, 0); // times, size, icon index
    u32le(&mut out, 1); // show normally
    out.resize(HEADER_SIZE, 0); // hotkey and reserved
    if let Some(ids) = id_list {
        out.extend_from_slice(&(ids.len() as u16).to_le_bytes());
        out.extend_from_slice(ids);
    }

    const INFO_HEADER: u32 = 0x24;
    const VOLUME_ID: u32 = 17; // size, type, serial, label offset, ""
    let volume_at = INFO_HEADER;
    let base_at = volume_at + VOLUME_ID;
    let suffix_at = base_at + ansi.len() as u32;
    let base_wide_at = suffix_at + 1;
    let suffix_wide_at = base_wide_at + wide.len() as u32;
    let size = suffix_wide_at + 2;
    for v in [
        size,
        INFO_HEADER,
        VOLUME_ID_AND_LOCAL_BASE_PATH,
        volume_at,
        base_at,
        0, // no network link
        suffix_at,
        base_wide_at,
        suffix_wide_at,
    ] {
        u32le(&mut out, v);
    }
    for v in [VOLUME_ID, 3, 0, 0x10] {
        u32le(&mut out, v); // a fixed drive, no serial, empty label
    }
    out.push(0);
    out.extend_from_slice(&ansi);
    out.push(0);
    out.extend_from_slice(&wide);
    out.extend_from_slice(&[0, 0]);
    u32le(&mut out, 0); // no extra data
    out
}

/// The shell's item ID list for `path` (as stored in a shortcut, with its
/// terminator), if the shell can parse the path.
#[cfg(windows)]
pub fn id_list(path: &std::path::Path) -> Option<Vec<u8>> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::{ILFree, ILGetSize, SHParseDisplayName};
    let slash = u16::from(b'/');
    let name: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .map(|u| if u == slash { u16::from(b'\\') } else { u })
        .chain([0])
        .collect();
    let mut pidl = std::ptr::null_mut();
    // SAFETY: `name` is NUL-terminated; on success `pidl` is ours to free.
    let hr = unsafe {
        SHParseDisplayName(
            name.as_ptr(),
            std::ptr::null_mut(),
            &mut pidl,
            0,
            std::ptr::null_mut(),
        )
    };
    if hr != 0 || pidl.is_null() {
        return None;
    }
    // SAFETY: `pidl` is a valid ID list of `ILGetSize` bytes; freed once.
    unsafe {
        let size = ILGetSize(pidl) as usize;
        let bytes = std::slice::from_raw_parts(pidl.cast::<u8>(), size).to_vec();
        ILFree(pidl);
        (size <= usize::from(u16::MAX)).then_some(bytes)
    }
}

/// True for names Windows treats as shortcuts to read.
pub fn is_shortcut(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".lnk")
}

/// The path a shortcut points to, if it has one (shortcuts to Control
/// Panel items and the like don't). Tries, in order, the LinkInfo block,
/// the shell item ID list and the environment-variable target.
pub fn target(bytes: &[u8]) -> Option<PathBuf> {
    if read_u32(bytes, 0)? as usize != HEADER_SIZE {
        return None;
    }
    let flags = read_u32(bytes, 0x14)?;
    let mut at = HEADER_SIZE;
    let mut id_list = None;
    if flags & HAS_ID_LIST != 0 {
        let size = read_u16(bytes, at)? as usize;
        id_list = bytes.get(at + 2..at + 2 + size);
        at += 2 + size;
    }
    let mut info = None;
    if flags & HAS_LINK_INFO != 0 {
        let size = read_u32(bytes, at)? as usize;
        info = bytes.get(at..at + size);
        at += size;
    }
    let from_info = info.and_then(link_info_path);
    let from_ids = || id_list.and_then(id_list_path);
    let from_env = || {
        let extra = skip_strings(bytes, at, flags)?;
        env_target(bytes.get(extra..)?)
    };
    from_info
        .or_else(from_ids)
        .or_else(from_env)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
}

/// Skips the optional counted strings (name, relative path, working dir,
/// arguments, icon location) that sit between LinkInfo and the extra data.
fn skip_strings(bytes: &[u8], mut at: usize, flags: u32) -> Option<usize> {
    let unit = if flags & IS_UNICODE != 0 { 2 } else { 1 };
    for bit in [0x4, 0x8, 0x10, 0x20, 0x40] {
        if flags & bit != 0 {
            at += 2 + unit * read_u16(bytes, at)? as usize;
        }
    }
    Some(at)
}

/// The target of an EnvironmentVariableDataBlock, with `%VARS%` expanded.
fn env_target(mut extra: &[u8]) -> Option<String> {
    loop {
        let size = read_u32(extra, 0)? as usize;
        if size < 8 {
            return None;
        }
        if read_u32(extra, 4)? == ENV_BLOCK && size >= 0x314 {
            let target = wide_at(extra.get(..0x314)?, 0x108)
                .filter(|t| !t.is_empty())
                .or_else(|| ansi_at(extra.get(..0x108)?, 8))?;
            return Some(expand_env(&target));
        }
        extra = extra.get(size..)?;
    }
}

/// Replaces `%NAME%` with the variable's value (left as-is when unset).
fn expand_env(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        let Some(len) = rest[start + 1..].find('%') else {
            break;
        };
        let name = &rest[start + 1..start + 1 + len];
        out.push_str(&rest[..start]);
        match std::env::var(name) {
            Ok(value) if !name.is_empty() => out.push_str(&value),
            _ => out.push_str(&rest[start..start + len + 2]),
        }
        rest = &rest[start + len + 2..];
    }
    out + rest
}

/// Builds a path from a shell item ID list: This PC or the user folder,
/// then a drive, then one item per folder (long names from the 0xBEEF0004
/// extension block, else the short 8.3 name).
fn id_list_path(mut list: &[u8]) -> Option<String> {
    let mut path = String::new();
    loop {
        let size = read_u16(list, 0)? as usize;
        if size == 0 {
            break;
        }
        let item = list.get(2..size)?;
        list = list.get(size..)?;
        let kind = *item.first()?;
        match kind & 0x70 {
            0x10 if kind == 0x1F => {
                let clsid = item.get(2..18)?;
                if clsid == USERS_FILES {
                    path = std::env::var("USERPROFILE").ok()?;
                } else if clsid != MY_COMPUTER {
                    return None; // another virtual folder (Control Panel, ...)
                }
            }
            0x20 => path = ansi_at(item, 1)?,
            0x30 => {
                let name = item_long_name(item).or_else(|| ansi_at(item, 12))?;
                path = join(path, &name);
            }
            _ => return None,
        }
    }
    Some(path)
}

/// The long name in a file entry's 0xBEEF0004 block. The block's offset
/// is in the item's last two bytes.
fn item_long_name(item: &[u8]) -> Option<String> {
    let offset = read_u16(item, item.len().checked_sub(2)?)? as usize;
    // Offsets count from the item's size field, which `item` leaves out.
    let block = item.get(offset.checked_sub(2)?..)?;
    if read_u32(block, 4)? != 0xBEEF_0004 {
        return None;
    }
    let version = read_u16(block, 2)?;
    let at = match version {
        0..=2 => return None,
        3..=6 => 20,
        7 => 38,
        8 => 42,
        _ => 46,
    };
    wide_at(block, at).filter(|n| !n.is_empty())
}

fn link_info_path(info: &[u8]) -> Option<String> {
    let header_size = read_u32(info, 4)? as usize;
    let flags = read_u32(info, 8)?;
    let unicode = header_size >= 0x24;
    let suffix = if unicode {
        wide_at(info, read_u32(info, 0x20)? as usize)
    } else {
        ansi_at(info, read_u32(info, 0x18)? as usize)
    }
    .unwrap_or_default();
    let base = if flags & VOLUME_ID_AND_LOCAL_BASE_PATH != 0 {
        if unicode {
            wide_at(info, read_u32(info, 0x1C)? as usize)?
        } else {
            ansi_at(info, read_u32(info, 0x10)? as usize)?
        }
    } else if flags & NETWORK_LINK_AND_PATH_SUFFIX != 0 {
        network_name(info, read_u32(info, 0x14)? as usize)?
    } else {
        return None;
    };
    Some(join(base, &suffix))
}

/// The share name (`\\server\share`) of a CommonNetworkRelativeLink.
fn network_name(info: &[u8], at: usize) -> Option<String> {
    let link = info.get(at..)?;
    let name_offset = read_u32(link, 8)? as usize;
    if name_offset > 0x14
        && let Some(name) = wide_at(link, read_u32(link, 0x14)? as usize)
    {
        return Some(name);
    }
    ansi_at(link, name_offset)
}

fn join(base: String, suffix: &str) -> String {
    if base.is_empty() {
        suffix.to_owned()
    } else if suffix.is_empty() {
        base
    } else if base.ends_with('\\') {
        base + suffix
    } else {
        base + "\\" + suffix
    }
}

fn read_u16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn read_u32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// A NUL-terminated string in the system code page. Paths are almost always
/// ASCII here (Windows also writes the Unicode copy when they are not).
fn ansi_at(bytes: &[u8], at: usize) -> Option<String> {
    let rest = bytes.get(at..)?;
    let end = rest.iter().position(|&b| b == 0)?;
    Some(rest[..end].iter().map(|&b| b as char).collect())
}

fn wide_at(bytes: &[u8], at: usize) -> Option<String> {
    let rest = bytes.get(at..)?;
    let units: Vec<u16> = rest
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .take_while(|&u| u != 0)
        .collect();
    if units.len() * 2 >= rest.len() {
        return None; // no terminator
    }
    Some(String::from_utf16_lossy(&units))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shortcut with an ID list to skip and a LinkInfo holding `base`
    /// and `suffix` (ANSI, or Unicode copies too when `wide`).
    fn shortcut(base: &str, suffix: &str, wide: bool) -> Vec<u8> {
        let mut out = vec![0u8; HEADER_SIZE];
        out[0..4].copy_from_slice(&(HEADER_SIZE as u32).to_le_bytes());
        out[0x14..0x18].copy_from_slice(&(HAS_ID_LIST | HAS_LINK_INFO).to_le_bytes());
        out.extend_from_slice(&3u16.to_le_bytes());
        out.extend_from_slice(&[9, 9, 9]);

        let header: u32 = if wide { 0x24 } else { 0x1C };
        let mut strings = Vec::new();
        let base_at = header as usize;
        strings.extend_from_slice(base.as_bytes());
        strings.push(0);
        let suffix_at = base_at + strings.len();
        strings.extend_from_slice(suffix.as_bytes());
        strings.push(0);
        let (mut wide_base_at, mut wide_suffix_at) = (0, 0);
        if wide {
            wide_base_at = base_at + strings.len();
            for u in base.encode_utf16().chain([0]) {
                strings.extend_from_slice(&u.to_le_bytes());
            }
            wide_suffix_at = base_at + strings.len();
            for u in suffix.encode_utf16().chain([0]) {
                strings.extend_from_slice(&u.to_le_bytes());
            }
        }
        let size = header as usize + strings.len();
        let mut info = Vec::new();
        for v in [
            size as u32,
            header,
            VOLUME_ID_AND_LOCAL_BASE_PATH,
            0, // VolumeID (not read)
            base_at as u32,
            0,
            suffix_at as u32,
        ] {
            info.extend_from_slice(&v.to_le_bytes());
        }
        if wide {
            info.extend_from_slice(&(wide_base_at as u32).to_le_bytes());
            info.extend_from_slice(&(wide_suffix_at as u32).to_le_bytes());
        }
        info.extend_from_slice(&strings);
        out.extend_from_slice(&info);
        out.extend_from_slice(&[0; 16]); // string data and extra blocks follow
        out
    }

    #[test]
    fn reads_local_targets() {
        let lnk = shortcut("C:\\Users\\me\\Projects", "", false);
        assert_eq!(target(&lnk), Some(PathBuf::from("C:\\Users\\me\\Projects")));
        let lnk = shortcut("C:\\", "Tools\\app.exe", false);
        assert_eq!(target(&lnk), Some(PathBuf::from("C:\\Tools\\app.exe")));
    }

    #[test]
    fn prefers_the_unicode_copy() {
        let lnk = shortcut("C:\\Users\\Zoë\\Bilder", "", true);
        assert_eq!(target(&lnk), Some(PathBuf::from("C:\\Users\\Zoë\\Bilder")));
    }

    fn item(data: &[u8]) -> Vec<u8> {
        let mut out = ((data.len() + 2) as u16).to_le_bytes().to_vec();
        out.extend_from_slice(data);
        out
    }

    /// A folder entry: short name, then a version 9 0xBEEF0004 block.
    fn folder_item(short: &str, long: &str) -> Vec<u8> {
        let mut data = vec![0x31, 0];
        data.extend_from_slice(&[0; 10]); // size, date, attributes
        data.extend_from_slice(short.as_bytes());
        data.push(0);
        if (data.len() + 2) % 2 == 1 {
            data.push(0);
        }
        let block_at = (data.len() + 2) as u16;
        let mut block = vec![0u8; 46];
        block[2..4].copy_from_slice(&9u16.to_le_bytes());
        block[4..8].copy_from_slice(&0xBEEF_0004u32.to_le_bytes());
        for u in long.encode_utf16().chain([0]) {
            block.extend_from_slice(&u.to_le_bytes());
        }
        block.extend_from_slice(&block_at.to_le_bytes());
        let len = block.len() as u16;
        block[0..2].copy_from_slice(&len.to_le_bytes());
        data.extend_from_slice(&block);
        item(&data)
    }

    fn id_list_shortcut(items: &[Vec<u8>]) -> Vec<u8> {
        let mut out = vec![0u8; HEADER_SIZE];
        out[0..4].copy_from_slice(&(HEADER_SIZE as u32).to_le_bytes());
        out[0x14..0x18].copy_from_slice(&HAS_ID_LIST.to_le_bytes());
        let list: Vec<u8> = items.concat();
        out.extend_from_slice(&((list.len() + 2) as u16).to_le_bytes());
        out.extend_from_slice(&list);
        out.extend_from_slice(&[0, 0]);
        out
    }

    #[test]
    fn reads_targets_from_the_item_id_list() {
        let mut root = vec![0x1F, 0x50];
        root.extend_from_slice(&MY_COMPUTER);
        let mut drive = vec![0x2F];
        drive.extend_from_slice(b"D:\\\0");
        drive.resize(23, 0);
        let lnk = id_list_shortcut(&[
            item(&root),
            item(&drive),
            folder_item("PROJEC~1", "Projects 2026"),
            folder_item("FERRIT~1", "ferrite"),
        ]);
        assert_eq!(
            target(&lnk),
            Some(PathBuf::from("D:\\Projects 2026\\ferrite"))
        );

        // Virtual folders (Control Panel, web links) have no path.
        let mut other = vec![0x1F, 0x50];
        other.extend_from_slice(&[7; 16]);
        assert_eq!(target(&id_list_shortcut(&[item(&other)])), None);
    }

    #[test]
    fn reads_and_expands_environment_targets() {
        let mut lnk = vec![0u8; HEADER_SIZE];
        lnk[0..4].copy_from_slice(&(HEADER_SIZE as u32).to_le_bytes());
        // Unicode, with a description string before the extra data.
        lnk[0x14..0x18].copy_from_slice(&(IS_UNICODE | 0x4 | 0x200).to_le_bytes());
        lnk.extend_from_slice(&2u16.to_le_bytes());
        lnk.extend_from_slice(&[b'h', 0, b'i', 0]);
        let mut block = vec![0u8; 0x314];
        block[0..4].copy_from_slice(&0x314u32.to_le_bytes());
        block[4..8].copy_from_slice(&ENV_BLOCK.to_le_bytes());
        let text = "%FERRITE_LNK_TEST%\\tools";
        for (i, u) in text.encode_utf16().enumerate() {
            block[0x108 + 2 * i..0x10A + 2 * i].copy_from_slice(&u.to_le_bytes());
        }
        lnk.extend_from_slice(&block);
        lnk.extend_from_slice(&[0; 4]);
        // SAFETY (edition 2024): no other test reads this variable.
        unsafe { std::env::set_var("FERRITE_LNK_TEST", "C:\\Apps") };
        assert_eq!(target(&lnk), Some(PathBuf::from("C:\\Apps\\tools")));
        assert_eq!(expand_env("%NOPE_NOT_SET% and %%"), "%NOPE_NOT_SET% and %%");
    }

    #[test]
    fn rejects_damaged_and_pathless_shortcuts() {
        let lnk = shortcut("C:\\data", "", false);
        for len in [0, 10, HEADER_SIZE, HEADER_SIZE + 4, lnk.len() / 2] {
            assert_eq!(target(&lnk[..len]), None, "cut at {len}");
        }
        let mut no_info = lnk.clone();
        no_info[0x14..0x18].copy_from_slice(&HAS_ID_LIST.to_le_bytes());
        assert_eq!(target(&no_info), None);
        assert_eq!(target(b"not a shortcut at all"), None);
        assert!(is_shortcut("Desktop.LNK") && !is_shortcut("notes.txt"));
    }

    #[test]
    fn written_shortcuts_read_back() {
        for (path, is_dir) in [
            (r"C:\Users\me\Documents", true),
            (r"D:\Fotos\Été 2024\plage.jpg", false),
        ] {
            let bytes = write(std::path::Path::new(path), is_dir, None);
            assert_eq!(target(&bytes), Some(PathBuf::from(path)), "{path}");
        }
    }
}
