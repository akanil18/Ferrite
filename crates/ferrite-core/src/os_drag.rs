//! Dragging files between Ferrite and other apps on Windows.
//!
//! In: the window toolkit reports which files hover over the window, but
//! not where the pointer is or which keys are held (another app owns the
//! mouse during its drag), so [`pointer`] asks Windows.
//!
//! Out: [`start`] runs the system's drag loop on its own thread, sharing
//! the window thread's input state, so the UI goes on painting meanwhile.
//!
//! Elsewhere [`pointer`] knows nothing and [`SUPPORTED`] is false.

use std::path::PathBuf;

/// Whether files can be dragged out of the window on this system.
pub const SUPPORTED: bool = cfg!(windows);

/// The mouse as the system sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pointer {
    /// Physical pixels from the top left of the window's client area.
    pub x: i32,
    pub y: i32,
    /// Our window is the one under the pointer.
    pub over_window: bool,
    pub ctrl: bool,
    pub shift: bool,
}

/// Where the mouse is relative to Ferrite's window; `None` when unknown.
pub fn pointer() -> Option<Pointer> {
    #[cfg(windows)]
    {
        sys::pointer()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Starts dragging `paths` for other apps to take, and calls `done` when
/// the drag ends (on another thread). The mouse button must be down.
pub fn start(
    paths: Vec<PathBuf>,
    done: impl FnOnce(Result<(), String>) + Send + 'static,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("ferrite-drag-out".into())
        .spawn(move || {
            #[cfg(windows)]
            let result = sys::drag(&paths);
            #[cfg(not(windows))]
            let result = {
                let _ = paths;
                Err("dragging to other apps works on Windows only".to_owned())
            };
            done(result);
        })
        .map(drop)
}

/// Tells the window that the left button is up: the system's drag loop
/// took the real event.
pub fn release_button() {
    #[cfg(windows)]
    sys::release_button();
}

#[cfg(windows)]
mod sys {
    use super::Pointer;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    use windows_sys::Win32::Foundation::{HWND, POINT};
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::System::Ole::{
        DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, OleInitialize, OleUninitialize,
    };
    use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_SHIFT};
    use windows_sys::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows_sys::Win32::UI::Shell::{
        BHID_DataObject, SHCreateShellItemArrayFromIDLists, SHDoDragDrop, SHParseDisplayName,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GA_ROOT, GetAncestor, GetCursorPos, GetWindowThreadProcessId, PostMessageW, WM_LBUTTONUP,
        WindowFromPoint,
    };
    use windows_sys::core::{GUID, HRESULT};

    const IID_IDATAOBJECT: GUID = GUID::from_u128(0x0000010e_0000_0000_c000_000000000046);

    #[repr(C)]
    struct IUnknownVtbl {
        query_interface: usize,
        add_ref: usize,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
    }

    #[repr(C)]
    struct IShellItemArrayVtbl {
        base: IUnknownVtbl,
        bind_to_handler: unsafe extern "system" fn(
            *mut c_void,
            *mut c_void,
            *const GUID,
            *const GUID,
            *mut *mut c_void,
        ) -> HRESULT,
    }

    /// A COM pointer released on drop.
    pub struct Com(pub *mut c_void);

    impl Drop for Com {
        fn drop(&mut self) {
            // SAFETY: a COM object starts with a pointer to its vtable, and
            // we own one reference.
            unsafe { ((**(self.0 as *const *const IUnknownVtbl)).release)(self.0) };
        }
    }

    /// An item ID list from the shell, freed on drop.
    struct Pidl(*mut ITEMIDLIST);

    impl Drop for Pidl {
        fn drop(&mut self) {
            // SAFETY: allocated by SHParseDisplayName.
            unsafe { CoTaskMemFree(self.0 as *const c_void) };
        }
    }

    /// OLE for this thread while alive.
    pub struct Ole;

    impl Ole {
        pub fn start() -> Result<Self, String> {
            // SAFETY: undone by drop, on the same thread.
            if unsafe { OleInitialize(std::ptr::null()) } < 0 {
                return Err("could not start COM".into());
            }
            Ok(Self)
        }
    }

    impl Drop for Ole {
        fn drop(&mut self) {
            // SAFETY: paired with a successful OleInitialize.
            unsafe { OleUninitialize() };
        }
    }

    /// Shares the input state of the window's thread (which holds the mouse
    /// button) with this one while alive.
    struct SharedInput {
        ours: u32,
        window: u32,
    }

    impl SharedInput {
        fn with(hwnd: HWND) -> Result<Self, String> {
            // SAFETY: plain queries and attaching our own two threads.
            unsafe {
                let window = GetWindowThreadProcessId(hwnd, std::ptr::null_mut());
                let ours = GetCurrentThreadId();
                if window == 0 || AttachThreadInput(ours, window, 1) == 0 {
                    return Err("could not take over the mouse".into());
                }
                Ok(Self { ours, window })
            }
        }
    }

    impl Drop for SharedInput {
        fn drop(&mut self) {
            // SAFETY: attached in `with`.
            unsafe { AttachThreadInput(self.ours, self.window, 0) };
        }
    }

    fn window() -> Option<HWND> {
        crate::window_frame::window().map(|h| h as HWND)
    }

    pub fn pointer() -> Option<Pointer> {
        let hwnd = window()?;
        let mut screen = POINT { x: 0, y: 0 };
        // SAFETY: valid out pointers; the window lives as long as the app.
        unsafe {
            if GetCursorPos(&mut screen) == 0 {
                return None;
            }
            let over_window = GetAncestor(WindowFromPoint(screen), GA_ROOT) == hwnd;
            let mut at = screen;
            if ScreenToClient(hwnd, &mut at) == 0 {
                return None;
            }
            let held = |key: u16| GetAsyncKeyState(i32::from(key)) < 0;
            Some(Pointer {
                x: at.x,
                y: at.y,
                over_window,
                ctrl: held(VK_CONTROL),
                shift: held(VK_SHIFT),
            })
        }
    }

    pub fn release_button() {
        if let Some(hwnd) = window() {
            // SAFETY: a plain message to our own window.
            unsafe { PostMessageW(hwnd, WM_LBUTTONUP, 0, 0) };
        }
    }

    fn parse(path: &Path) -> Result<Pidl, String> {
        let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut pidl = std::ptr::null_mut();
        // SAFETY: `name` is NUL-terminated; out pointers are valid.
        let hr = unsafe {
            SHParseDisplayName(
                name.as_ptr(),
                std::ptr::null_mut(),
                &mut pidl,
                0,
                std::ptr::null_mut(),
            )
        };
        if hr < 0 || pidl.is_null() {
            return Err(format!("Windows doesn't know {}", path.display()));
        }
        Ok(Pidl(pidl))
    }

    /// The shell's data object for `paths`: the same one Explorer drags.
    pub fn data_object(paths: &[PathBuf]) -> Result<Com, String> {
        let pidls = paths
            .iter()
            .map(|p| parse(p))
            .collect::<Result<Vec<_>, _>>()?;
        let raw: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| p.0.cast_const()).collect();
        let failed = |hr: HRESULT| format!("Windows could not drag this (0x{:08x})", hr as u32);
        let mut out = std::ptr::null_mut();
        // SAFETY: absolute lists that live through the call; they are copied.
        let hr =
            unsafe { SHCreateShellItemArrayFromIDLists(raw.len() as u32, raw.as_ptr(), &mut out) };
        if hr < 0 || out.is_null() {
            return Err(failed(hr));
        }
        let items = Com(out);
        let mut out = std::ptr::null_mut();
        // SAFETY: `items` is a live IShellItemArray.
        let hr = unsafe {
            let vtbl = &**(items.0 as *const *const IShellItemArrayVtbl);
            (vtbl.bind_to_handler)(
                items.0,
                std::ptr::null_mut(),
                &BHID_DataObject,
                &IID_IDATAOBJECT,
                &mut out,
            )
        };
        if hr < 0 || out.is_null() {
            return Err(failed(hr));
        }
        Ok(Com(out))
    }

    pub fn drag(paths: &[PathBuf]) -> Result<(), String> {
        let _ole = Ole::start()?;
        let data = data_object(paths)?;
        let hwnd = window().ok_or("no window to drag from")?;
        let _input = SharedInput::with(hwnd)?;
        let mut effect = 0;
        // SAFETY: a live data object; the shell supplies the drop source and
        // the picture by the pointer. Runs its own loop until the drop.
        let hr = unsafe {
            SHDoDragDrop(
                std::ptr::null_mut(),
                data.0,
                std::ptr::null_mut(),
                DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK,
                &mut effect,
            )
        };
        // A target that only reports "moved" leaves deleting the original to
        // the source. Ferrite never deletes for good, so it stays.
        if hr < 0 {
            return Err(format!("the drag failed (0x{:08x})", hr as u32));
        }
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::sys;
    use std::ffi::c_void;
    use std::path::PathBuf;
    use windows_sys::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, STGMEDIUM, TYMED_HGLOBAL};
    use windows_sys::Win32::System::Ole::{CF_HDROP, ReleaseStgMedium};
    use windows_sys::Win32::UI::Shell::DragQueryFileW;

    /// What another app reads from the drag: the CF_HDROP file list.
    fn file_list(data: &sys::Com) -> Vec<PathBuf> {
        type GetData =
            unsafe extern "system" fn(*mut c_void, *const FORMATETC, *mut STGMEDIUM) -> i32;
        let format = FORMATETC {
            cfFormat: CF_HDROP,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT,
            lindex: -1,
            tymed: TYMED_HGLOBAL as u32,
        };
        // SAFETY: GetData is IDataObject's first method after IUnknown's
        // three; the medium is released after reading.
        unsafe {
            let vtbl = *(data.0 as *const *const usize);
            let get_data: GetData = std::mem::transmute(*vtbl.add(3));
            let mut medium: STGMEDIUM = std::mem::zeroed();
            assert!(get_data(data.0, &format, &mut medium) >= 0);
            let drop = medium.u.hGlobal;
            let count = DragQueryFileW(drop, u32::MAX, std::ptr::null_mut(), 0);
            let files = (0..count)
                .map(|i| {
                    let mut buf = [0u16; 1024];
                    let n = DragQueryFileW(drop, i, buf.as_mut_ptr(), buf.len() as u32);
                    PathBuf::from(String::from_utf16_lossy(&buf[..n as usize]))
                })
                .collect();
            ReleaseStgMedium(&mut medium);
            files
        }
    }

    #[test]
    fn other_apps_see_every_dragged_file() {
        let _ole = sys::Ole::start().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let sub = tmp.path().join("folder");
        std::fs::create_dir(&sub).unwrap();
        let one = tmp.path().join("one ü.txt");
        let two = sub.join("two.txt");
        std::fs::write(&one, "1").unwrap();
        std::fs::write(&two, "2").unwrap();
        // Also from different folders at once.
        let paths = [one, sub, two];
        let data = sys::data_object(&paths).unwrap();
        let mut seen = file_list(&data);
        // The shell spells out short names (`RUNNER~1`) and picks the order.
        let mut want = paths.to_vec();
        for list in [&mut seen, &mut want] {
            for path in list.iter_mut() {
                *path = std::fs::canonicalize(&path).unwrap();
            }
            list.sort();
        }
        assert_eq!(seen, want);
    }

    #[test]
    fn a_missing_file_cannot_be_dragged() {
        let _ole = sys::Ole::start().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        assert!(sys::data_object(&[tmp.path().join("gone.txt")]).is_err());
    }
}
