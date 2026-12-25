//! Letting go of drives so Windows can eject them.
//!
//! [`Listener`] keeps a directory handle on each non-system drive with a
//! device notification on it, the way File Explorer does. When Windows asks
//! to remove a drive (Safely Remove, or our own [`eject`]) or another program
//! locks its volume, the handle is closed and the app hears about it through
//! [`Leaving`], so it can move panes and the terminal off the drive and drop
//! its watchers before Windows decides. [`eject`] asks Plug and Play to
//! remove the device and names what refused when it fails.
//!
//! Windows only: elsewhere [`SUPPORTED`] is false and nothing runs.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crossbeam_channel::{Receiver, Sender};

pub const SUPPORTED: bool = cfg!(windows);

/// Windows is about to remove `root` (`E:\`). Send on `done` once Ferrite
/// has let go of it; Windows waits for that (up to a couple of seconds).
pub struct Leaving {
    pub root: PathBuf,
    pub done: Sender<()>,
}

/// What the listener heard.
pub enum DriveEvent {
    /// Windows wants to remove a drive.
    Leaving(Leaving),
    /// A drive was plugged in (or a disk image mounted) while Ferrite ran.
    Arrived(PathBuf),
}

/// Hears removal requests and new drives on its own thread.
pub struct Listener {
    rx: Receiver<DriveEvent>,
}

impl Listener {
    /// Starts listening; `waker` is called when a request arrives.
    pub fn start(waker: Arc<dyn Fn() + Send + Sync>) -> Option<Self> {
        let (tx, rx) = crossbeam_channel::unbounded();
        imp::start(tx, waker).then_some(Self { rx })
    }

    pub fn try_recv(&self) -> Option<DriveEvent> {
        self.rx.try_recv().ok()
    }
}

/// Whether `path` is on the drive `root`.
pub fn on_drive(path: &Path, root: &Path) -> bool {
    path.starts_with(root)
}

/// Asks Windows to eject the device holding `root`. Blocks for up to a few
/// seconds: call it off the UI thread. The error says what refused.
pub fn eject(root: &Path) -> Result<(), String> {
    imp::eject(root)
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub fn start(_: Sender<DriveEvent>, _: Arc<dyn Fn() + Send + Sync>) -> bool {
        false
    }

    pub fn eject(_: &Path) -> Result<(), String> {
        Err("Ejecting drives is only supported on Windows".into())
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::os::windows::ffi::OsStrExt;
    use std::time::Duration;

    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        CM_Get_Parent, CM_Request_Device_EjectW, CR_SUCCESS, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
        PNP_VETO_TYPE, SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
        SP_DEVINFO_DATA, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces,
        SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
    };
    use windows_sys::Win32::Foundation::{
        CloseHandle, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, LRESULT, WPARAM,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, GetDriveTypeW, GetLogicalDrives, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{
        GUID_DEVINTERFACE_DISK, IOCTL_STORAGE_GET_DEVICE_NUMBER, STORAGE_DEVICE_NUMBER,
    };
    use windows_sys::Win32::System::WindowsProgramming::{
        DRIVE_CDROM, DRIVE_FIXED, DRIVE_REMOVABLE,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DBT_CUSTOMEVENT, DBT_DEVICEQUERYREMOVE, DBT_DEVICEQUERYREMOVEFAILED,
        DBT_DEVICEREMOVECOMPLETE, DBT_DEVICEREMOVEPENDING, DBT_DEVTYP_HANDLE, DEV_BROADCAST_HANDLE,
        DEVICE_NOTIFY_WINDOW_HANDLE, DefWindowProcW, DispatchMessageW, GUID_IO_VOLUME_LOCK,
        GUID_IO_VOLUME_LOCK_FAILED, GUID_IO_VOLUME_UNLOCK, GWLP_WNDPROC, GetMessageW, HDEVNOTIFY,
        MSG, RegisterDeviceNotificationW, SetTimer, SetWindowLongPtrW,
        UnregisterDeviceNotification, WM_DEVICECHANGE, WM_TIMER, WS_POPUP,
    };

    /// How long Windows is held while Ferrite lets go of a drive.
    const ANSWER_WAIT: Duration = Duration::from_millis(2000);
    /// Extra time for watcher threads and the shell to follow.
    const SETTLE: Duration = Duration::from_millis(300);
    /// Seconds between checks for new drives (arrivals also trigger one).
    const RESCAN_MS: u32 = 5000;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    /// One watched drive.
    struct Watched {
        handle: HANDLE,
        notify: HDEVNOTIFY,
    }

    struct State {
        hwnd: HWND,
        tx: Sender<DriveEvent>,
        waker: Arc<dyn Fn() + Send + Sync>,
        drives: BTreeMap<PathBuf, Watched>,
        /// The first scan is done: later new drives are arrivals.
        started: bool,
    }

    thread_local! {
        static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    }

    pub fn start(tx: Sender<DriveEvent>, waker: Arc<dyn Fn() + Send + Sync>) -> bool {
        std::thread::Builder::new()
            .name("ferrite-eject".into())
            .spawn(move || run(tx, waker))
            .is_ok()
    }

    fn run(tx: Sender<DriveEvent>, waker: Arc<dyn Fn() + Send + Sync>) {
        let class = wide("STATIC");
        // SAFETY: a hidden top-level window of a system class (top-level so
        // volume broadcasts reach it); it is never shown.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                std::ptr::null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        if hwnd.is_null() {
            log::warn!("drive listener: no window");
            return;
        }
        STATE.with(|s| {
            *s.borrow_mut() = Some(State {
                hwnd,
                tx,
                waker,
                drives: BTreeMap::new(),
                started: false,
            })
        });
        // SAFETY: our own window; `wndproc` matches WNDPROC.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, wndproc as *const () as isize) };
        rescan();
        STATE.with(|s| {
            if let Some(state) = s.borrow_mut().as_mut() {
                state.started = true;
            }
        });
        // SAFETY: a timer on our own window.
        unsafe { SetTimer(hwnd, 1, RESCAN_MS, None) };
        let mut msg = MSG::default();
        // SAFETY: a standard message loop on this thread's window.
        while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
            unsafe { DispatchMessageW(&msg) };
        }
    }

    /// Drives worth watching: removable ones and fixed ones other than the
    /// Windows drive (external disks report as fixed).
    fn candidates() -> Vec<PathBuf> {
        let system = std::env::var("SystemDrive")
            .unwrap_or_else(|_| "C:".into())
            .to_ascii_uppercase();
        // SAFETY: no arguments.
        let mask = unsafe { GetLogicalDrives() };
        (0..26u8)
            .filter(|i| mask & (1 << i) != 0)
            .map(|i| format!("{}:", (b'A' + i) as char))
            .filter(|letter| *letter != system)
            .filter(|letter| {
                // SAFETY: NUL-terminated root path.
                let kind = unsafe { GetDriveTypeW(wide(&format!("{letter}\\")).as_ptr()) };
                kind == DRIVE_REMOVABLE || kind == DRIVE_FIXED
            })
            .map(|letter| PathBuf::from(format!("{letter}\\")))
            .collect()
    }

    /// Starts watching drives that appeared.
    fn rescan() {
        let found = candidates();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            let Some(state) = s.as_mut() else { return };
            for root in found {
                if state.drives.contains_key(&root) {
                    continue;
                }
                if let Some(w) = watch(state.hwnd, &root) {
                    if state.started && state.tx.send(DriveEvent::Arrived(root.clone())).is_ok() {
                        (state.waker)();
                    }
                    state.drives.insert(root, w);
                }
            }
        });
    }

    fn open(root: &Path) -> Option<HANDLE> {
        let path: Vec<u16> = root.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: NUL-terminated path; no security attributes or template.
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        (handle != INVALID_HANDLE_VALUE).then_some(handle)
    }

    fn watch(hwnd: HWND, root: &Path) -> Option<Watched> {
        let handle = open(root)?;
        let filter = DEV_BROADCAST_HANDLE {
            dbch_size: std::mem::size_of::<DEV_BROADCAST_HANDLE>() as u32,
            dbch_devicetype: DBT_DEVTYP_HANDLE,
            dbch_handle: handle,
            ..Default::default()
        };
        // SAFETY: `filter` is a valid DEV_BROADCAST_HANDLE for our window.
        let notify = unsafe {
            RegisterDeviceNotificationW(
                hwnd,
                &filter as *const _ as *const _,
                DEVICE_NOTIFY_WINDOW_HANDLE,
            )
        };
        if notify.is_null() {
            // SAFETY: we own the handle.
            unsafe { CloseHandle(handle) };
            return None;
        }
        Some(Watched { handle, notify })
    }

    /// Closes the drive's handle (keeping the notification, which tells us
    /// whether the removal went ahead).
    fn close(w: &mut Watched) {
        if !w.handle.is_null() {
            // SAFETY: we own the handle and null it after closing.
            unsafe { CloseHandle(w.handle) };
            w.handle = std::ptr::null_mut();
        }
    }

    fn forget(w: &mut Watched) {
        close(w);
        // SAFETY: our own registration, unregistered once.
        unsafe { UnregisterDeviceNotification(w.notify) };
    }

    /// The drive whose notification `notify` is.
    fn root_of(state: &State, notify: HDEVNOTIFY) -> Option<PathBuf> {
        state
            .drives
            .iter()
            .find(|(_, w)| w.notify == notify)
            .map(|(root, _)| root.clone())
    }

    /// Windows wants the drive: let go of it and ask the app to do the same.
    fn leaving(root: &Path) {
        let answer = STATE.with(|s| {
            let mut s = s.borrow_mut();
            let state = s.as_mut()?;
            if let Some(w) = state.drives.get_mut(root) {
                close(w);
            }
            let (done, wait) = crossbeam_channel::bounded(1);
            let leaving = Leaving {
                root: root.to_path_buf(),
                done,
            };
            state.tx.send(DriveEvent::Leaving(leaving)).ok()?;
            (state.waker)();
            Some(wait)
        });
        if let Some(wait) = answer
            && wait.recv_timeout(ANSWER_WAIT).is_ok()
        {
            std::thread::sleep(SETTLE);
        }
    }

    /// Opens the drive's handle again (the removal or lock was called off).
    fn reopen(root: &Path) {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            let Some(state) = s.as_mut() else { return };
            if let Some(mut w) = state.drives.remove(root) {
                forget(&mut w);
            }
            if let Some(w) = watch(state.hwnd, root) {
                state.drives.insert(root.to_path_buf(), w);
            }
        });
    }

    fn removed(root: &Path) {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            if let Some(mut w) = s.as_mut().and_then(|s| s.drives.remove(root)) {
                forget(&mut w);
            }
        });
    }

    fn device_change(event: u32, data: LPARAM) {
        if data == 0 {
            rescan();
            return;
        }
        // SAFETY: for these events Windows passes a DEV_BROADCAST_HDR.
        let header = unsafe { &*(data as *const DEV_BROADCAST_HANDLE) };
        if header.dbch_devicetype != DBT_DEVTYP_HANDLE {
            rescan();
            return;
        }
        let Some(root) = STATE.with(|s| {
            s.borrow()
                .as_ref()
                .and_then(|state| root_of(state, header.dbch_hdevnotify))
        }) else {
            return;
        };
        match event {
            DBT_DEVICEQUERYREMOVE => leaving(&root),
            DBT_DEVICEQUERYREMOVEFAILED => reopen(&root),
            DBT_DEVICEREMOVEPENDING | DBT_DEVICEREMOVECOMPLETE => removed(&root),
            DBT_CUSTOMEVENT => {
                let guid = header.dbch_eventguid;
                let same = |g: windows_sys::core::GUID| {
                    (g.data1, g.data2, g.data3, g.data4)
                        == (guid.data1, guid.data2, guid.data3, guid.data4)
                };
                if same(GUID_IO_VOLUME_LOCK) {
                    leaving(&root);
                } else if same(GUID_IO_VOLUME_UNLOCK) || same(GUID_IO_VOLUME_LOCK_FAILED) {
                    reopen(&root);
                }
            }
            _ => {}
        }
    }

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        match msg {
            WM_DEVICECHANGE => {
                device_change(w as u32, l);
                1
            }
            WM_TIMER => {
                rescan();
                0
            }
            // SAFETY: default handling for everything else.
            _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
        }
    }

    /// The disk number of the volume at `root` (`E:\`).
    fn device_number(path: &[u16]) -> Option<STORAGE_DEVICE_NUMBER> {
        // SAFETY: NUL-terminated path; zero access is enough for the query.
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut number = STORAGE_DEVICE_NUMBER::default();
        let mut got = 0u32;
        // SAFETY: the out buffer matches the control code's output type.
        let ok = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_STORAGE_GET_DEVICE_NUMBER,
                std::ptr::null(),
                0,
                &mut number as *mut _ as *mut _,
                std::mem::size_of::<STORAGE_DEVICE_NUMBER>() as u32,
                &mut got,
                std::ptr::null_mut(),
            )
        };
        // SAFETY: we own the handle.
        unsafe { CloseHandle(handle) };
        (ok != 0).then_some(number)
    }

    /// The device instance of the disk with this number.
    fn disk_instance(number: &STORAGE_DEVICE_NUMBER) -> Option<u32> {
        // SAFETY: a present-interfaces query for disks.
        let set = unsafe {
            SetupDiGetClassDevsW(
                &GUID_DEVINTERFACE_DISK,
                std::ptr::null(),
                std::ptr::null_mut(),
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            )
        };
        if set as HANDLE == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut found = None;
        for index in 0.. {
            let mut iface = SP_DEVICE_INTERFACE_DATA {
                cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..Default::default()
            };
            // SAFETY: `iface` has its size set; `set` is valid.
            let more = unsafe {
                SetupDiEnumDeviceInterfaces(
                    set,
                    std::ptr::null(),
                    &GUID_DEVINTERFACE_DISK,
                    index,
                    &mut iface,
                )
            };
            if more == 0 {
                break;
            }
            // Room for the detail struct and a long device path, aligned.
            let mut buf = vec![0u64; 512];
            let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            // SAFETY: `buf` is large and aligned enough for the header.
            unsafe {
                (*detail).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32
            };
            let mut info = SP_DEVINFO_DATA {
                cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            // SAFETY: buffer size passed matches `buf`.
            let ok = unsafe {
                SetupDiGetDeviceInterfaceDetailW(
                    set,
                    &iface,
                    detail,
                    (buf.len() * 8) as u32,
                    std::ptr::null_mut(),
                    &mut info,
                )
            };
            if ok == 0 {
                continue;
            }
            // SAFETY: Windows wrote a NUL-terminated path after cbSize.
            let path = unsafe {
                let start = std::ptr::addr_of!((*detail).DevicePath) as *const u16;
                let len = (0..).take_while(|&i| *start.add(i) != 0).count();
                std::slice::from_raw_parts(start, len + 1).to_vec()
            };
            if device_number(&path).is_some_and(|n| {
                n.DeviceNumber == number.DeviceNumber && n.DeviceType == number.DeviceType
            }) {
                found = Some(info.DevInst);
                break;
            }
        }
        // SAFETY: the set from SetupDiGetClassDevsW, destroyed once.
        unsafe { SetupDiDestroyDeviceInfoList(set) };
        found
    }

    fn veto_reason(kind: PNP_VETO_TYPE, name: &str) -> String {
        let what = match kind {
            1 | 7 => "a program has files open on it",
            2 => "a service is using it",
            3 => "Windows is using it",
            4 => "a driver refused",
            5 => "it is not removable",
            6 => "another device depends on it",
            8 | 9 => "a driver refused",
            10 => "it is a paging or system disk",
            11 => "a program refused",
            12 => "a program blocked it",
            _ => "it is in use",
        };
        if name.is_empty() {
            format!("Windows can't eject it: {what}")
        } else {
            format!("Windows can't eject it: {what} ({name})")
        }
    }

    /// Disc drives, including a mounted disk image: the shell's Eject verb
    /// opens the tray or unmounts the image.
    fn eject_disc(letter: &str) -> Result<(), String> {
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        let verb = wide("eject");
        let file = wide(&format!("{letter}\\"));
        // SAFETY: NUL-terminated strings that outlive the call.
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
            )
        } as isize;
        if result > 32 {
            Ok(())
        } else {
            Err(format!("Windows can't eject {letter} (code {result})"))
        }
    }

    pub fn eject(root: &Path) -> Result<(), String> {
        let letter = root
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_owned();
        // SAFETY: NUL-terminated root path.
        if unsafe { GetDriveTypeW(wide(&format!("{letter}\\")).as_ptr()) } == DRIVE_CDROM {
            return eject_disc(&letter);
        }
        let number = device_number(&wide(&format!(r"\\.\{letter}")))
            .ok_or_else(|| format!("{letter} is not a disk Windows can eject"))?;
        let disk = disk_instance(&number).ok_or("Windows doesn't list this disk")?;
        let mut parent = 0u32;
        // SAFETY: out pointer is valid.
        let has_parent = unsafe { CM_Get_Parent(&mut parent, disk, 0) } == CR_SUCCESS;
        let target = if has_parent { parent } else { disk };
        let mut reason = String::new();
        for _ in 0..3 {
            let mut kind: PNP_VETO_TYPE = 0;
            let mut name = [0u16; 260];
            // SAFETY: buffer and length match; `target` came from Windows.
            let result = unsafe {
                CM_Request_Device_EjectW(target, &mut kind, name.as_mut_ptr(), name.len() as u32, 0)
            };
            if result == CR_SUCCESS && kind == 0 {
                return Ok(());
            }
            let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            reason = veto_reason(kind, &String::from_utf16_lossy(&name[..end]));
            std::thread::sleep(Duration::from_millis(400));
        }
        Err(reason)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_system_drive_is_never_watched() {
            let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
            assert!(
                !candidates()
                    .iter()
                    .any(|r| r.to_string_lossy().starts_with(&system))
            );
        }

        #[test]
        fn vetoes_read_as_sentences() {
            assert!(veto_reason(1, "").contains("files open"));
            assert!(veto_reason(11, "notepad.exe").ends_with("(notepad.exe)"));
        }

        #[test]
        fn ejecting_something_that_is_not_a_drive_says_so() {
            // Not a drive letter, so nothing real is ever ejected here.
            let err = eject(Path::new(r"ZZ:\")).unwrap_err();
            assert!(err.contains("ZZ:"), "{err}");
        }
    }
}
