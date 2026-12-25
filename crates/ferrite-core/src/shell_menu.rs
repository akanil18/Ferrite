//! The Windows shell context menu ("Show more options"): the entries other
//! apps add (7-Zip, VS Code, Git, Defender, Share). It runs on its own
//! thread with its own hidden owner window, so the UI never waits on it.
//! Delete and Rename come back to Ferrite, which does them undoably.

use std::path::PathBuf;

/// What the user picked in the shell menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Picked {
    /// Closed without choosing.
    Nothing,
    /// The shell ran the command.
    Done,
    /// Ferrite should do this itself: `delete` or `rename`.
    Verb(String),
}

/// Whether this system has a shell menu.
pub const SUPPORTED: bool = cfg!(windows);

/// The verb of the Windows share sheet entry ("Share").
pub const SHARE_VERB: &str = "windows.modernshare";

/// Runs the shell menu entry with language-neutral `verb` (such as
/// [`SHARE_VERB`]) for `paths` without showing the menu. Blocks while the
/// shell starts it: call on a worker thread.
pub fn invoke_verb(paths: &[PathBuf], verb: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        sys::show(paths, sys::Mode::Verb(verb, false)).map(|_| ())
    }
    #[cfg(not(windows))]
    {
        let _ = (paths, verb);
        Err("the shell menu is a Windows feature".into())
    }
}

/// Shows the shell menu for `paths` (all in one folder) at the mouse.
/// Blocks until the menu closes: call on a worker thread.
pub fn show(paths: &[PathBuf]) -> Result<Picked, String> {
    #[cfg(windows)]
    {
        sys::show(paths, sys::Mode::Show).map(|(picked, _)| picked)
    }
    #[cfg(not(windows))]
    {
        let _ = paths;
        Err("the shell menu is a Windows feature".into())
    }
}

#[cfg(windows)]
mod sys {
    use super::Picked;
    use std::cell::Cell;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::System::Ole::{OleInitialize, OleUninitialize};
    use windows_sys::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows_sys::Win32::UI::Shell::{
        CMF_EXTENDEDVERBS, CMF_NORMAL, CMIC_MASK_PTINVOKE, CMINVOKECOMMANDINFOEX, GCS_VERBW,
        SHBindToParent, SHParseDisplayName,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow, GWLP_WNDPROC,
        GetCursorPos, GetMenuItemCount, GetMenuItemID, HMENU, PostMessageW, SetForegroundWindow,
        SetWindowLongPtrW, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx, WM_DRAWITEM,
        WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR, WM_NULL, WS_EX_TOOLWINDOW, WS_POPUP,
    };
    use windows_sys::core::{GUID, HRESULT};

    const CMIC_MASK_UNICODE: u32 = 0x4000;
    const FIRST: u32 = 1;
    const LAST: u32 = 0x7FFF;

    const IID_ISHELLFOLDER: GUID = GUID::from_u128(0x000214e6_0000_0000_c000_000000000046);
    const IID_ICONTEXTMENU: GUID = GUID::from_u128(0x000214e4_0000_0000_c000_000000000046);
    const IID_ICONTEXTMENU2: GUID = GUID::from_u128(0x000214f4_0000_0000_c000_000000000046);
    const IID_ICONTEXTMENU3: GUID = GUID::from_u128(0xbcfce0a0_ec17_11d0_8d10_00a0c90f2719);

    #[repr(C)]
    struct IUnknownVtbl {
        query_interface:
            unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
        add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
    }

    #[repr(C)]
    struct IShellFolderVtbl {
        base: IUnknownVtbl,
        parse_display_name: usize,
        enum_objects: usize,
        bind_to_object: usize,
        bind_to_storage: usize,
        compare_ids: usize,
        create_view_object: usize,
        get_attributes_of: usize,
        get_ui_object_of: unsafe extern "system" fn(
            *mut c_void,
            HWND,
            u32,
            *const *const ITEMIDLIST,
            *const GUID,
            *mut u32,
            *mut *mut c_void,
        ) -> HRESULT,
        get_display_name_of: usize,
        set_name_of: usize,
    }

    #[repr(C)]
    struct IContextMenuVtbl {
        base: IUnknownVtbl,
        query_context_menu:
            unsafe extern "system" fn(*mut c_void, HMENU, u32, u32, u32, u32) -> HRESULT,
        invoke_command: unsafe extern "system" fn(*mut c_void, *const c_void) -> HRESULT,
        get_command_string:
            unsafe extern "system" fn(*mut c_void, usize, u32, *const u32, *mut u8, u32) -> HRESULT,
        // IContextMenu2
        handle_menu_msg: unsafe extern "system" fn(*mut c_void, u32, WPARAM, LPARAM) -> HRESULT,
        // IContextMenu3
        handle_menu_msg2:
            unsafe extern "system" fn(*mut c_void, u32, WPARAM, LPARAM, *mut LRESULT) -> HRESULT,
    }

    /// A COM pointer released on drop.
    struct Com(*mut c_void);

    impl Com {
        fn vtbl<T>(&self) -> &T {
            // SAFETY: a COM object starts with a pointer to its vtable; the
            // caller names the interface the pointer was asked for as.
            unsafe { &**(self.0 as *const *const T) }
        }

        fn query(&self, iid: &GUID) -> Option<Com> {
            let mut out = std::ptr::null_mut();
            let vtbl: &IUnknownVtbl = self.vtbl();
            // SAFETY: a live COM pointer and a valid out pointer.
            let hr = unsafe { (vtbl.query_interface)(self.0, iid, &mut out) };
            (hr >= 0 && !out.is_null()).then_some(Com(out))
        }
    }

    impl Drop for Com {
        fn drop(&mut self) {
            let vtbl: &IUnknownVtbl = self.vtbl();
            // SAFETY: we own one reference.
            unsafe { (vtbl.release)(self.0) };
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

    thread_local! {
        /// The menu being shown, for owner-drawn submenus ("Send to").
        static MENU: Cell<(*mut c_void, u8)> = const { Cell::new((std::ptr::null_mut(), 0)) };
    }

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if matches!(
            msg,
            WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR
        ) {
            let (menu, version) = MENU.with(Cell::get);
            if !menu.is_null() {
                // SAFETY: `menu` is the live IContextMenu2/3 set by `show`.
                let vtbl = unsafe { &**(menu as *const *const IContextMenuVtbl) };
                if version == 3 {
                    let mut result: LRESULT = 0;
                    // SAFETY: as above.
                    if unsafe { (vtbl.handle_menu_msg2)(menu, msg, w, l, &mut result) } >= 0 {
                        return result;
                    }
                } else if version == 2 {
                    // SAFETY: as above.
                    unsafe { (vtbl.handle_menu_msg)(menu, msg, w, l) };
                    return 0;
                }
            }
        }
        // SAFETY: plain default handling.
        unsafe { DefWindowProcW(hwnd, msg, w, l) }
    }

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain([0]).collect()
    }

    /// OLE for this thread while alive.
    struct Ole;

    impl Drop for Ole {
        fn drop(&mut self) {
            // SAFETY: paired with a successful OleInitialize.
            unsafe { OleUninitialize() };
        }
    }

    /// The hidden window that owns the menu, destroyed on drop.
    struct Owner(HWND);

    impl Drop for Owner {
        fn drop(&mut self) {
            // SAFETY: created by us on this thread.
            unsafe { DestroyWindow(self.0) };
        }
    }

    /// What [`show`] does with the menu it builds.
    #[derive(Clone, Copy)]
    pub enum Mode<'a> {
        /// Show it at the mouse.
        Show,
        /// Count its entries without showing it (tests).
        #[cfg_attr(not(test), allow(dead_code))]
        Dry,
        /// Run the entry with this verb without showing the menu; with
        /// `true`, only check that it exists (tests).
        Verb(&'a str, bool),
    }

    pub fn show(paths: &[PathBuf], mode: Mode) -> Result<(Picked, usize), String> {
        let Some(first) = paths.first() else {
            return Ok((Picked::Nothing, 0));
        };
        let parent = first.parent();
        let paths: Vec<&PathBuf> = paths.iter().filter(|p| p.parent() == parent).collect();
        // SAFETY: once per call on this thread, undone by `Ole`'s drop.
        if unsafe { OleInitialize(std::ptr::null()) } < 0 {
            return Err("could not start COM".into());
        }
        let _ole = Ole;

        let mut pidls = Vec::new();
        for path in &paths {
            let name = wide(path);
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
            pidls.push(Pidl(pidl));
        }
        let mut children: Vec<*const ITEMIDLIST> = Vec::new();
        let mut folder = None;
        for pidl in &pidls {
            let mut ptr = std::ptr::null_mut();
            let mut child = std::ptr::null_mut();
            // SAFETY: a valid pidl; `child` points into it (kept alive).
            let hr = unsafe { SHBindToParent(pidl.0, &IID_ISHELLFOLDER, &mut ptr, &mut child) };
            if hr < 0 || ptr.is_null() {
                return Err("Windows could not open the folder".into());
            }
            let this = Com(ptr);
            if folder.is_none() {
                folder = Some(this);
            }
            children.push(child);
        }
        let folder = folder.ok_or("nothing selected")?;

        let mut pos = POINT { x: 0, y: 0 };
        // SAFETY: valid out pointer.
        unsafe { GetCursorPos(&mut pos) };
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        // SAFETY: a plain hidden tool window owned by this thread.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class.as_ptr(),
                std::ptr::null(),
                WS_POPUP,
                pos.x,
                pos.y,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        if hwnd.is_null() {
            return Err("could not make the menu's window".into());
        }
        let owner = Owner(hwnd);
        // SAFETY: our own window; the new procedure handles every message.
        unsafe { SetWindowLongPtrW(owner.0, GWLP_WNDPROC, wndproc as *const () as isize) };

        let mut ptr = std::ptr::null_mut();
        let vtbl: &IShellFolderVtbl = folder.vtbl();
        // SAFETY: `children` are child pidls of `folder`.
        let hr = unsafe {
            (vtbl.get_ui_object_of)(
                folder.0,
                owner.0,
                children.len() as u32,
                children.as_ptr(),
                &IID_ICONTEXTMENU,
                std::ptr::null_mut(),
                &mut ptr,
            )
        };
        if hr < 0 || ptr.is_null() {
            return Err("Windows has no menu for this".into());
        }
        let menu = Com(ptr);
        let (newer, version) = match menu.query(&IID_ICONTEXTMENU3) {
            Some(m) => (Some(m), 3),
            None => match menu.query(&IID_ICONTEXTMENU2) {
                Some(m) => (Some(m), 2),
                None => (None, 1),
            },
        };
        // SAFETY: a fresh, empty popup menu.
        let hmenu = unsafe { CreatePopupMenu() };
        if hmenu.is_null() {
            return Err("could not make a menu".into());
        }
        let cm: &IContextMenuVtbl = menu.vtbl();
        // SAFETY: `hmenu` is ours; the id range is FIRST..=LAST.
        let hr = unsafe {
            (cm.query_context_menu)(
                menu.0,
                hmenu,
                0,
                FIRST,
                LAST,
                CMF_NORMAL | CMF_EXTENDEDVERBS,
            )
        };
        if hr < 0 {
            // SAFETY: ours.
            unsafe { DestroyMenu(hmenu) };
            return Err("Windows could not fill the menu".into());
        }
        match mode {
            Mode::Show => {}
            Mode::Dry => {
                // SAFETY: ours.
                let count = unsafe { GetMenuItemCount(hmenu) };
                // SAFETY: ours, never shown.
                unsafe { DestroyMenu(hmenu) };
                return Ok((Picked::Nothing, count.max(0) as usize));
            }
            Mode::Verb(want, check_only) => {
                let found = find_verb(&menu, hmenu, want);
                // SAFETY: ours, never shown.
                unsafe { DestroyMenu(hmenu) };
                let offset = found.ok_or_else(|| format!("Windows has no \"{want}\" here"))?;
                if check_only {
                    return Ok((Picked::Done, 1));
                }
                return invoke(&menu, owner.0, offset, pos, &paths).map(|p| (p, 1));
            }
        }
        if let Some(m) = &newer {
            MENU.with(|c| c.set((m.0, version)));
        }
        // SAFETY: our window, on this thread; the menu runs its own loop.
        let id = unsafe {
            SetForegroundWindow(owner.0);
            let id = TrackPopupMenuEx(
                hmenu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                pos.x,
                pos.y,
                owner.0,
                std::ptr::null(),
            );
            PostMessageW(owner.0, WM_NULL, 0, 0);
            id
        };
        MENU.with(|c| c.set((std::ptr::null_mut(), 0)));
        let picked = if id <= 0 {
            Ok(Picked::Nothing)
        } else {
            let offset = id as u32 - FIRST;
            match verb(&menu, offset).as_deref() {
                Some(v @ ("delete" | "rename")) => Ok(Picked::Verb(v.to_owned())),
                _ => invoke(&menu, owner.0, offset, pos, &paths),
            }
        };
        // SAFETY: ours, no longer shown.
        unsafe { DestroyMenu(hmenu) };
        drop(newer);
        picked.map(|p| (p, 0))
    }

    /// The offset of the top-level entry whose verb is `want`.
    fn find_verb(menu: &Com, hmenu: HMENU, want: &str) -> Option<u32> {
        // SAFETY: ours.
        let count = unsafe { GetMenuItemCount(hmenu) };
        (0..count.max(0)).find_map(|i| {
            // SAFETY: an index within the menu.
            let id = unsafe { GetMenuItemID(hmenu, i) };
            let offset = id.checked_sub(FIRST).filter(|_| id != u32::MAX)?;
            verb(menu, offset)
                .is_some_and(|v| v == want)
                .then_some(offset)
        })
    }

    /// The language-neutral verb of menu entry `offset` ("delete", ...).
    fn verb(menu: &Com, offset: u32) -> Option<String> {
        let cm: &IContextMenuVtbl = menu.vtbl();
        let mut buf = [0u16; 128];
        // SAFETY: GCS_VERBW writes at most `buf.len()` UTF-16 units.
        let hr = unsafe {
            (cm.get_command_string)(
                menu.0,
                offset as usize,
                GCS_VERBW,
                std::ptr::null(),
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
            )
        };
        if hr < 0 {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]).to_lowercase())
    }

    fn invoke(
        menu: &Com,
        hwnd: HWND,
        offset: u32,
        pos: POINT,
        paths: &[&PathBuf],
    ) -> Result<Picked, String> {
        let dir = paths
            .first()
            .and_then(|p| p.parent())
            .map(wide)
            .unwrap_or_else(|| vec![0]);
        let info = CMINVOKECOMMANDINFOEX {
            cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
            fMask: CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE,
            hwnd,
            lpVerb: offset as usize as *const u8,
            lpVerbW: offset as usize as *const u16,
            lpDirectoryW: dir.as_ptr(),
            nShow: 1, // SW_SHOWNORMAL
            ptInvoke: pos,
            ..Default::default()
        };
        let cm: &IContextMenuVtbl = menu.vtbl();
        // SAFETY: `info` is a valid CMINVOKECOMMANDINFOEX; the verb is an
        // offset (MAKEINTRESOURCE), as the API allows.
        let hr = unsafe { (cm.invoke_command)(menu.0, (&raw const info).cast()) };
        if hr < 0 {
            return Err(format!("the command failed (0x{:08x})", hr as u32));
        }
        Ok(Picked::Done)
    }
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn builds_the_shell_menu_for_a_file() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("menu-test.txt");
        std::fs::write(&file, "x").unwrap();
        let (_, entries) = super::sys::show(&[file], super::sys::Mode::Dry).unwrap();
        assert!(entries > 3, "only {entries} entries");
    }

    #[test]
    fn finds_verbs_without_showing_the_menu() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("verb-test.txt");
        std::fs::write(&file, "x").unwrap();
        // "open" is on every file; nothing runs in check-only mode.
        let found = super::sys::show(
            std::slice::from_ref(&file),
            super::sys::Mode::Verb("open", true),
        );
        assert!(found.is_ok(), "{found:?}");
        let missing = super::sys::show(&[file], super::sys::Mode::Verb("no-such-verb", true));
        assert!(missing.is_err());
    }

    /// Desktop Windows has the share sheet; servers (CI) may not.
    #[test]
    #[ignore]
    fn the_share_sheet_verb_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("share-test.txt");
        std::fs::write(&file, "x").unwrap();
        let mode = super::sys::Mode::Verb(super::SHARE_VERB, true);
        let found = super::sys::show(&[file], mode);
        assert!(found.is_ok(), "{found:?}");
    }
}
