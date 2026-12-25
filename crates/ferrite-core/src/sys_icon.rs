//! File icons from the system (the ones Explorer shows), as RGBA pixels.
//!
//! On Windows the shell gives the icon registered for a file type (from the
//! extension alone, without touching the disk) or, for programs, shortcuts
//! and `.ico` files, the file's own icon. Elsewhere there are none and the
//! themed icons are drawn. Call from a worker thread: the shell may load
//! icon handlers.

use std::path::Path;

/// An icon's pixels, row by row, RGBA with straight alpha.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Icon {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Whether files of this name carry their own icon (asked per file).
pub fn has_own_icon(name: &str) -> bool {
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "exe" | "lnk" | "ico" | "url" | "appref-ms" | "msc" | "cpl" | "scr"
    )
}

/// What icons are cached under: the extension, or the path for files with
/// their own icon.
pub fn cache_key(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if has_own_icon(&name) {
        format!("file:{}", path.display())
    } else {
        let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
        format!("ext:{ext}")
    }
}

/// Whether this system has icons to give.
pub const SUPPORTED: bool = cfg!(windows);

/// The icon for `path`: its own icon when [`has_own_icon`], else the one
/// for its extension. `None` without system icons, or when there is none.
pub fn load(path: &Path) -> Option<Icon> {
    let name = path.file_name()?.to_string_lossy().into_owned();
    imp::load(path, has_own_icon(&name))
}

#[cfg(windows)]
mod imp {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC,
        GetDIBits, GetObjectW, ReleaseDC,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
    use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    use windows_sys::Win32::UI::Shell::{
        SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, ICONINFO};

    use super::Icon;

    thread_local! {
        static COM: () = {
            // The shell wants COM on threads that ask it for icons.
            // SAFETY: plain call; a failure (already initialized) is fine.
            unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
        };
    }

    pub fn load(path: &Path, own: bool) -> Option<Icon> {
        COM.with(|_| ());
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut flags = SHGFI_ICON | SHGFI_LARGEICON;
        if !own {
            // From the extension alone: the file is never opened.
            flags |= SHGFI_USEFILEATTRIBUTES;
        }
        // SAFETY: `info` is a plain struct the call fills; `wide` ends in 0.
        let icon = unsafe {
            let mut info: SHFILEINFOW = std::mem::zeroed();
            let ok = SHGetFileInfoW(
                wide.as_ptr(),
                FILE_ATTRIBUTE_NORMAL,
                &mut info,
                std::mem::size_of::<SHFILEINFOW>() as u32,
                flags,
            );
            if ok == 0 || info.hIcon.is_null() {
                return None;
            }
            info.hIcon
        };
        // SAFETY: `icon` is a valid icon we own; it is destroyed below.
        let pixels = unsafe { icon_pixels(icon) };
        unsafe { DestroyIcon(icon) };
        pixels
    }

    /// Reads an icon's color (and, for icons without alpha, its mask).
    unsafe fn icon_pixels(
        icon: windows_sys::Win32::UI::WindowsAndMessaging::HICON,
    ) -> Option<Icon> {
        let mut info: ICONINFO = unsafe { std::mem::zeroed() };
        if unsafe { GetIconInfo(icon, &mut info) } == 0 {
            return None;
        }
        let color = info.hbmColor;
        let mask = info.hbmMask;
        let result = if color.is_null() {
            None
        } else {
            unsafe { read_icon(color, mask) }
        };
        unsafe {
            if !color.is_null() {
                DeleteObject(color);
            }
            if !mask.is_null() {
                DeleteObject(mask);
            }
        }
        result
    }

    unsafe fn read_icon(
        color: windows_sys::Win32::Graphics::Gdi::HBITMAP,
        mask: windows_sys::Win32::Graphics::Gdi::HBITMAP,
    ) -> Option<Icon> {
        let mut bitmap: BITMAP = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<BITMAP>() as i32;
        if unsafe { GetObjectW(color, size, (&raw mut bitmap).cast()) } == 0 {
            return None;
        }
        let (w, h) = (bitmap.bmWidth, bitmap.bmHeight.abs());
        if !(1..=256).contains(&w) || !(1..=256).contains(&h) {
            return None;
        }
        let mut bgra = unsafe { bits(color, w, h)? };
        // Old icons have no alpha: take transparency from the mask.
        if bgra.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
            let masked = if mask.is_null() {
                None
            } else {
                unsafe { bits(mask, w, h) }
            };
            for (i, p) in bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let clear = masked.as_ref().is_some_and(|m| m[i * 4] != 0);
                p[3] = if clear { 0 } else { 255 };
            }
        }
        for p in bgra.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
        }
        Some(Icon {
            width: w as u32,
            height: h as u32,
            rgba: bgra,
        })
    }

    /// A bitmap's pixels as top-down 32-bit BGRA.
    unsafe fn bits(
        bitmap: windows_sys::Win32::Graphics::Gdi::HBITMAP,
        w: i32,
        h: i32,
    ) -> Option<Vec<u8>> {
        let mut header: BITMAPINFO = unsafe { std::mem::zeroed() };
        header.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..unsafe { std::mem::zeroed() }
        };
        let mut out = vec![0u8; (w * h * 4) as usize];
        let dc = unsafe { GetDC(std::ptr::null_mut()) };
        if dc.is_null() {
            return None;
        }
        let lines = unsafe {
            GetDIBits(
                dc,
                bitmap,
                0,
                h as u32,
                out.as_mut_ptr().cast(),
                &mut header,
                DIB_RGB_COLORS,
            )
        };
        unsafe { ReleaseDC(std::ptr::null_mut(), dc) };
        (lines == h).then_some(out)
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn load(_path: &std::path::Path, _own: bool) -> Option<super::Icon> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_share_icons_by_extension_except_programs() {
        assert_eq!(cache_key(Path::new("C:/a/Report.PDF")), "ext:pdf");
        assert_eq!(cache_key(Path::new("/b/notes.pdf")), "ext:pdf");
        assert_eq!(cache_key(Path::new("/b/Makefile")), "ext:");
        assert!(cache_key(Path::new("/b/setup.exe")).starts_with("file:"));
        assert!(has_own_icon("Game.LNK") && !has_own_icon("a.txt"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_gives_an_icon_for_a_text_file_without_reading_it() {
        // The file does not exist: the icon comes from the extension.
        let icon = load(Path::new("Z:/nowhere/notes.txt")).expect("icon");
        assert!(icon.width >= 16 && icon.height >= 16);
        assert_eq!(icon.rgba.len(), (icon.width * icon.height * 4) as usize);
        assert!(
            icon.rgba.as_chunks::<4>().0.iter().any(|p| p[3] > 0),
            "not blank"
        );
    }
}
