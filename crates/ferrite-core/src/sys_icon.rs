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
    // Reading a file's own icon opens it, which would download a cloud file.
    let own = has_own_icon(&name)
        && !crate::remote::is_remote(path)
        && !crate::cloud::is_online_only(path);
    imp::load(path, own)
}

/// Files whose thumbnail the system can make (and Ferrite can't): videos,
/// documents and camera formats, when a handler for them is installed.
pub fn has_system_thumbnail(name: &str) -> bool {
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
    SUPPORTED
        && matches!(
            ext.to_ascii_lowercase().as_str(),
            "mp4"
                | "m4v"
                | "mov"
                | "mkv"
                | "avi"
                | "wmv"
                | "webm"
                | "mpg"
                | "mpeg"
                | "flv"
                | "3gp"
                | "pdf"
                | "doc"
                | "docx"
                | "xls"
                | "xlsx"
                | "ppt"
                | "pptx"
                | "odt"
                | "ods"
                | "odp"
                | "heic"
                | "heif"
                | "avif"
                | "psd"
        )
}

/// The system's thumbnail for the file at `path`, fitted in `side` × `side`
/// (at most 256). `None` when it has none. Slow the first time; the system
/// caches it. Never downloads cloud files.
pub fn thumbnail(path: &Path, side: u32) -> Option<Icon> {
    if crate::remote::is_remote(path) || crate::cloud::is_online_only(path) {
        return None;
    }
    imp::thumbnail(path, side.min(256))
}

/// Undoes premultiplied alpha. Pixels without any alpha are opaque.
#[cfg(any(windows, test))]
fn straighten_alpha(rgba: &mut [u8]) {
    let opaque = rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 0);
    for p in rgba.as_chunks_mut::<4>().0 {
        if opaque {
            p[3] = 255;
        } else if p[3] != 0 {
            let a = u32::from(p[3]);
            for c in &mut p[..3] {
                *c = (u32::from(*c) * 255 / a).min(255) as u8;
            }
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows_sys::Win32::Foundation::SIZE;
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC,
        GetDIBits, GetObjectW, HBITMAP, ReleaseDC,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
    use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    use windows_sys::Win32::UI::Shell::{
        SHCreateItemFromParsingName, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON,
        SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, ICONINFO};
    use windows_sys::core::{GUID, HRESULT};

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

    const IID_IMAGE_FACTORY: GUID = GUID::from_u128(0xbcc18b79_ba16_442f_80c4_8a59c30c463b);
    /// A real thumbnail or nothing (never the file's icon).
    const SIIGBF_THUMBNAILONLY: i32 = 0x8;

    #[repr(C)]
    struct ImageFactoryVtbl {
        query_interface:
            unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
        add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
        get_image: unsafe extern "system" fn(*mut c_void, SIZE, i32, *mut HBITMAP) -> HRESULT,
    }

    pub fn thumbnail(path: &Path, side: u32) -> Option<Icon> {
        COM.with(|_| ());
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut factory: *mut c_void = std::ptr::null_mut();
        // SAFETY: `wide` ends in 0; `factory` receives an owned interface.
        let hr = unsafe {
            SHCreateItemFromParsingName(
                wide.as_ptr(),
                std::ptr::null_mut(),
                &IID_IMAGE_FACTORY,
                &mut factory,
            )
        };
        if hr < 0 || factory.is_null() {
            return None;
        }
        let size = SIZE {
            cx: side as i32,
            cy: side as i32,
        };
        let mut bitmap: HBITMAP = std::ptr::null_mut();
        // SAFETY: `factory` is an IShellItemImageFactory, released once here;
        // the bitmap it returns is ours and deleted below.
        unsafe {
            let vtbl = *factory.cast::<*const ImageFactoryVtbl>();
            let hr = ((*vtbl).get_image)(factory, size, SIIGBF_THUMBNAILONLY, &mut bitmap);
            ((*vtbl).release)(factory);
            if hr < 0 || bitmap.is_null() {
                return None;
            }
            let pixels = bitmap_pixels(bitmap);
            DeleteObject(bitmap);
            let (width, height, mut rgba) = pixels?;
            super::straighten_alpha(&mut rgba);
            Some(Icon {
                width,
                height,
                rgba,
            })
        }
    }

    /// A bitmap's size and RGBA pixels, alpha as stored.
    unsafe fn bitmap_pixels(bitmap: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
        let mut info: BITMAP = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<BITMAP>() as i32;
        if unsafe { GetObjectW(bitmap, size, (&raw mut info).cast()) } == 0 {
            return None;
        }
        let (w, h) = (info.bmWidth, info.bmHeight.abs());
        if !(1..=256).contains(&w) || !(1..=256).contains(&h) {
            return None;
        }
        let mut pixels = unsafe { bits(bitmap, w, h)? };
        for p in pixels.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
        }
        Some((w as u32, h as u32, pixels))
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

    unsafe fn read_icon(color: HBITMAP, mask: HBITMAP) -> Option<Icon> {
        let (width, height, mut rgba) = unsafe { bitmap_pixels(color)? };
        // Old icons have no alpha: take transparency from the mask.
        if rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
            let masked = if mask.is_null() {
                None
            } else {
                unsafe { bits(mask, width as i32, height as i32) }
            };
            for (i, p) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let clear = masked.as_ref().is_some_and(|m| m[i * 4] != 0);
                p[3] = if clear { 0 } else { 255 };
            }
        }
        Some(Icon {
            width,
            height,
            rgba,
        })
    }

    /// A bitmap's pixels as top-down 32-bit BGRA.
    unsafe fn bits(bitmap: HBITMAP, w: i32, h: i32) -> Option<Vec<u8>> {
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

    pub fn thumbnail(_path: &std::path::Path, _side: u32) -> Option<super::Icon> {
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

    #[test]
    fn alpha_is_straightened() {
        let mut half = vec![64, 0, 128, 128, 0, 0, 0, 0];
        straighten_alpha(&mut half);
        assert_eq!(half, [127, 0, 255, 128, 0, 0, 0, 0]);
        let mut none = vec![1, 2, 3, 0];
        straighten_alpha(&mut none);
        assert_eq!(none, [1, 2, 3, 255]);
    }

    /// Bitmaps have a built-in thumbnail handler on every Windows, so they
    /// stand in for the video and document handlers here.
    #[cfg(windows)]
    #[test]
    fn windows_makes_thumbnails_the_right_way_up() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("two.bmp");
        // 64 x 64, 24-bit, stored bottom-up: blue below, red on top.
        let mut bmp = b"BM".to_vec();
        for v in [
            54u32 + 64 * 64 * 3,
            0,
            54,
            40,
            64,
            64,
            1 | (24 << 16),
            0,
            0,
            0,
            0,
            0,
            0,
        ] {
            bmp.extend(v.to_le_bytes());
        }
        for y in 0..64 {
            for _ in 0..64 {
                bmp.extend(if y < 32 { [255u8, 0, 0] } else { [0, 0, 255] });
            }
        }
        std::fs::write(&path, bmp).unwrap();
        let t = thumbnail(&path, 64).expect("thumbnail");
        assert!(t.width <= 64 && t.height <= 64);
        let at = |y: u32| {
            let i = ((y * t.width + t.width / 2) * 4) as usize;
            [t.rgba[i], t.rgba[i + 1], t.rgba[i + 2], t.rgba[i + 3]]
        };
        let (top, bottom) = (at(t.height / 8), at(t.height * 7 / 8));
        assert!(top[0] > 200 && top[2] < 60 && top[3] == 255, "{top:?}");
        assert!(bottom[2] > 200 && bottom[0] < 60, "{bottom:?}");
        assert!(thumbnail(&tmp.path().join("gone.mp4"), 64).is_none());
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
