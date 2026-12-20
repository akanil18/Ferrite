//! The system clipboard for files (Windows): what Explorer, Outlook or
//! Teams copy can be pasted here and the other way round. Files travel as
//! `CF_HDROP` with a "Preferred DropEffect" saying copy or move; images
//! (`CF_DIB`) and text (`CF_UNICODETEXT`) can be pasted as new files.
//! Calls can wait for another program holding the clipboard: run them off
//! the UI thread.

use std::path::PathBuf;

/// What the clipboard holds, as far as Ferrite cares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Content {
    Files {
        paths: Vec<PathBuf>,
        cut: bool,
    },
    /// A bitmap, as the bytes of a `.bmp` file.
    Image(Vec<u8>),
    Text(String),
    Nothing,
}

/// Whether this system has a clipboard Ferrite can use for files.
pub const AVAILABLE: bool = cfg!(windows);

/// Puts `paths` on the clipboard; `cut` asks the paste to move them.
pub fn write_files(paths: &[PathBuf], cut: bool) -> Result<(), String> {
    sys::write_files(paths, cut)
}

/// Reads the clipboard: files first, then an image, then text.
pub fn read() -> Result<Content, String> {
    sys::read()
}

/// Changes every time anything is copied (by any program).
pub fn sequence() -> u32 {
    sys::sequence()
}

/// The `CF_HDROP` block: a DROPFILES header, then each path in UTF-16 with
/// a NUL, then one more NUL.
pub fn drop_files_block(paths: &[PathBuf]) -> Vec<u8> {
    const HEADER: u32 = 20; // pFiles, pt.x, pt.y, fNC, fWide
    let mut out = Vec::new();
    for v in [HEADER, 0, 0, 0, 1] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for path in paths {
        let text = path.to_string_lossy();
        for unit in text.encode_utf16().chain([0]) {
            out.extend_from_slice(&unit.to_le_bytes());
        }
    }
    out.extend_from_slice(&[0, 0]);
    out
}

/// A `.bmp` file around a packed DIB (what `CF_DIB` holds), so image
/// decoders can read it. None if the header doesn't make sense.
pub fn dib_to_bmp(dib: &[u8]) -> Option<Vec<u8>> {
    let u32_at = |at: usize| Some(u32::from_le_bytes(dib.get(at..at + 4)?.try_into().ok()?));
    let u16_at = |at: usize| Some(u16::from_le_bytes(dib.get(at..at + 2)?.try_into().ok()?));
    let header = u32_at(0)? as usize;
    if !(12..=dib.len()).contains(&header) {
        return None;
    }
    let (bits, compression, used) = if header == 12 {
        (u16_at(10)?, 0, 0)
    } else {
        (u16_at(14)?, u32_at(16)?, u32_at(32)?)
    };
    let palette_entry = if header == 12 { 3 } else { 4 };
    let colors = match (used, bits) {
        (0, 1..=8) => 1usize << bits,
        (n, _) => n as usize,
    };
    // BI_BITFIELDS with the plain 40-byte header keeps its masks after it.
    let masks = if header == 40 && compression == 3 {
        12
    } else {
        0
    };
    let offset = 14 + header + masks + colors * palette_entry;
    let size = 14 + dib.len();
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(size as u32).to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&(offset as u32).to_le_bytes());
    out.extend_from_slice(dib);
    Some(out)
}

#[cfg(windows)]
mod sys {
    use super::*;
    use std::os::windows::ffi::OsStringExt;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{GlobalFree, HANDLE};
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
        IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
    };
    use windows_sys::Win32::System::Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT};
    use windows_sys::Win32::UI::Shell::DragQueryFileW;

    const DROPEFFECT_COPY: u32 = 1;
    const DROPEFFECT_MOVE: u32 = 2;
    const DROPEFFECT_LINK: u32 = 4;

    /// Holds the clipboard open; closes it when dropped.
    struct Open;

    impl Open {
        /// Another program may have it open for a moment: retry briefly.
        fn new() -> Result<Self, String> {
            for _ in 0..20 {
                // SAFETY: no owner window; closed again in Drop.
                if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                    return Ok(Open);
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err("another program is using the clipboard".into())
        }
    }

    impl Drop for Open {
        fn drop(&mut self) {
            // SAFETY: opened in `new`.
            unsafe { CloseClipboard() };
        }
    }

    fn drop_effect_format() -> u32 {
        let name: Vec<u16> = "Preferred DropEffect".encode_utf16().chain([0]).collect();
        // SAFETY: NUL-terminated name.
        unsafe { RegisterClipboardFormatW(name.as_ptr()) }
    }

    /// Copies `bytes` into a movable global block and hands it to the
    /// clipboard (which then owns it).
    fn set(format: u32, bytes: &[u8]) -> Result<(), String> {
        // SAFETY: the block is `bytes.len()` long; it is freed here unless
        // the clipboard takes it.
        unsafe {
            let block = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
            if block.is_null() {
                return Err("out of memory".into());
            }
            let dest = GlobalLock(block) as *mut u8;
            if dest.is_null() {
                GlobalFree(block);
                return Err("could not lock clipboard memory".into());
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dest, bytes.len());
            GlobalUnlock(block);
            if SetClipboardData(format, block as HANDLE).is_null() {
                GlobalFree(block);
                return Err("Windows refused the clipboard data".into());
            }
        }
        Ok(())
    }

    /// The bytes of a clipboard block (the clipboard keeps owning it).
    fn get(format: u32) -> Option<Vec<u8>> {
        // SAFETY: the clipboard is open; the block is read while locked.
        unsafe {
            let block = GetClipboardData(format);
            if block.is_null() {
                return None;
            }
            let size = GlobalSize(block);
            let src = GlobalLock(block) as *const u8;
            if src.is_null() {
                return None;
            }
            let bytes = std::slice::from_raw_parts(src, size).to_vec();
            GlobalUnlock(block);
            Some(bytes)
        }
    }

    pub fn write_files(paths: &[PathBuf], cut: bool) -> Result<(), String> {
        let _open = Open::new()?;
        // SAFETY: the clipboard is open.
        unsafe { EmptyClipboard() };
        set(CF_HDROP as u32, &drop_files_block(paths))?;
        let effect = if cut {
            DROPEFFECT_MOVE
        } else {
            DROPEFFECT_COPY | DROPEFFECT_LINK
        };
        set(drop_effect_format(), &effect.to_le_bytes())
    }

    pub fn read() -> Result<Content, String> {
        let _open = Open::new()?;
        // SAFETY: the clipboard is open for every call below.
        unsafe {
            if IsClipboardFormatAvailable(CF_HDROP as u32) != 0 {
                let drop = GetClipboardData(CF_HDROP as u32);
                if !drop.is_null() {
                    let count = DragQueryFileW(drop, u32::MAX, std::ptr::null_mut(), 0);
                    let mut paths = Vec::new();
                    for i in 0..count {
                        let len = DragQueryFileW(drop, i, std::ptr::null_mut(), 0);
                        let mut buf = vec![0u16; len as usize + 1];
                        let got = DragQueryFileW(drop, i, buf.as_mut_ptr(), buf.len() as u32);
                        buf.truncate(got as usize);
                        paths.push(PathBuf::from(std::ffi::OsString::from_wide(&buf)));
                    }
                    let effect = get(drop_effect_format())
                        .and_then(|b| Some(u32::from_le_bytes(b.get(..4)?.try_into().ok()?)))
                        .unwrap_or(DROPEFFECT_COPY);
                    let cut = effect & DROPEFFECT_MOVE != 0 && effect & DROPEFFECT_COPY == 0;
                    return Ok(Content::Files { paths, cut });
                }
            }
            if IsClipboardFormatAvailable(CF_DIB as u32) != 0
                && let Some(bmp) = get(CF_DIB as u32).as_deref().and_then(dib_to_bmp)
            {
                return Ok(Content::Image(bmp));
            }
            if IsClipboardFormatAvailable(CF_UNICODETEXT as u32) != 0
                && let Some(bytes) = get(CF_UNICODETEXT as u32)
            {
                let units: Vec<u16> = bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&c| u16::from_le_bytes(c))
                    .take_while(|&u| u != 0)
                    .collect();
                return Ok(Content::Text(String::from_utf16_lossy(&units)));
            }
        }
        Ok(Content::Nothing)
    }

    pub fn sequence() -> u32 {
        // SAFETY: no arguments.
        unsafe { GetClipboardSequenceNumber() }
    }
}

#[cfg(not(windows))]
mod sys {
    use super::*;

    pub fn write_files(_: &[PathBuf], _: bool) -> Result<(), String> {
        Ok(()) // Ferrite's own clipboard still works
    }

    pub fn read() -> Result<Content, String> {
        Ok(Content::Nothing)
    }

    pub fn sequence() -> u32 {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drop_files_block_layout() {
        let block = drop_files_block(&[PathBuf::from("C:\\a"), PathBuf::from("D:\\é")]);
        assert_eq!(&block[..4], &20u32.to_le_bytes());
        assert_eq!(&block[16..20], &1u32.to_le_bytes(), "wide");
        let units: Vec<u16> = block[20..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        let want: Vec<u16> = "C:\\a\0D:\\é\0\0".encode_utf16().collect();
        assert_eq!(units, want);
    }

    #[test]
    fn dib_becomes_a_bmp_file() {
        // A 1x1 32-bit BITMAPINFOHEADER image.
        let mut dib = Vec::new();
        for v in [40u32, 1, 1] {
            dib.extend_from_slice(&v.to_le_bytes());
        }
        dib.extend_from_slice(&1u16.to_le_bytes()); // planes
        dib.extend_from_slice(&32u16.to_le_bytes()); // bits
        dib.extend_from_slice(&[0; 24]); // compression .. important colors
        dib.extend_from_slice(&[10, 20, 30, 255]);
        let bmp = dib_to_bmp(&dib).unwrap();
        assert_eq!(&bmp[..2], b"BM");
        assert_eq!(u32::from_le_bytes(bmp[10..14].try_into().unwrap()), 54);
        assert_eq!(bmp.len(), 14 + dib.len());
        assert_eq!(dib_to_bmp(&[1, 2, 3]), None);
    }

    #[test]
    #[cfg(windows)]
    #[ignore = "uses the real clipboard; run alone with --ignored"]
    fn files_round_trip_through_the_clipboard() {
        let paths = vec![PathBuf::from("C:\\Windows\\win.ini")];
        write_files(&paths, true).unwrap();
        assert_eq!(read().unwrap(), Content::Files { paths, cut: true });
    }
}
