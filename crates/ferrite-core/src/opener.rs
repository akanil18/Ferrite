//! Hands files to the operating system: open with the default app, choose
//! another app, run as administrator, or show in the system file manager.
//! Every call can block (the shell may load handlers or show a dialog), so
//! callers run it on a worker thread.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::shortcut;

/// What to do with a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Launch {
    /// The default app (folder shortcuts open in Ferrite instead).
    Open,
    /// The system "Open with" chooser.
    OpenWith,
    /// The default app, elevated (Windows shows the UAC prompt).
    RunAsAdmin,
    /// The system file manager, with the file selected.
    Reveal,
    /// The system's Properties dialog (Windows).
    Properties,
    /// Mount a disk image (`.iso`, `.vhd`, `.vhdx`) as a drive (Windows).
    Mount,
    /// The Windows Format dialog for a drive root. Ferrite never formats
    /// anything itself, and refuses the Windows drive.
    Format,
}

/// Disk images Windows can mount.
pub fn is_disk_image(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        ["iso", "vhd", "vhdx"]
            .iter()
            .any(|x| e.eq_ignore_ascii_case(x))
    })
}

/// What happened, when it worked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Launched {
    /// The system took the file.
    Started,
    /// A shortcut to a folder: Ferrite should go there itself.
    Folder(PathBuf),
}

/// Does `how` with `path`. Blocks: run it off the UI thread.
pub fn launch(how: Launch, path: &Path) -> Result<Launched, String> {
    if how == Launch::Open
        && let Some(dir) = folder_shortcut(path)
    {
        return Ok(Launched::Folder(dir));
    }
    let path = plain(path);
    match how {
        Launch::Open => sys::open(&path),
        Launch::OpenWith => sys::open_with(&path),
        Launch::RunAsAdmin => sys::run_as_admin(&path),
        Launch::Reveal => sys::reveal(&path),
        Launch::Properties => sys::properties(&path),
        Launch::Mount if is_disk_image(&path) => sys::mount(&path),
        Launch::Mount => Err("only .iso, .vhd and .vhdx files can be mounted".into()),
        Launch::Format => sys::format(&path),
    }
    .map(|()| Launched::Started)
}

/// Where a `.lnk` file points, if that is a folder.
fn folder_shortcut(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    if !shortcut::is_shortcut(name) {
        return None;
    }
    // Shortcuts are small; anything big is not one worth reading.
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > 1 << 20 {
        return None;
    }
    let target = shortcut::target(&std::fs::read(path).ok()?)?;
    target.is_dir().then_some(target)
}

/// Drops the `\\?\` prefix the shell does not understand.
fn plain(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        Some(rest) => PathBuf::from(format!(r"\\{}", &rest[4..])),
        None => path.to_path_buf(),
    }
}

/// `E:\` -> 4 (A is 0), for drive roots only.
pub fn drive_index(root: &Path) -> Option<u32> {
    let text = root.to_string_lossy();
    let text = text.trim_end_matches(['\\', '/']);
    let mut chars = text.chars();
    match (chars.next(), chars.next(), chars.next()) {
        (Some(letter), Some(':'), None) if letter.is_ascii_alphabetic() => {
            Some(letter.to_ascii_uppercase() as u32 - 'A' as u32)
        }
        _ => None,
    }
}

/// Whether drive `index` (A is 0) may be offered for formatting: never the
/// Windows drive `system` (`C:`).
pub fn may_format(index: u32, system: &str) -> bool {
    drive_index(Path::new(system)) != Some(index)
}

/// Starts `cmd` without waiting for it, reporting only a failure to start.
fn spawn(mut cmd: Command) -> Result<(), String> {
    cmd.spawn()
        .map(drop)
        .map_err(|e| format!("could not start {:?}: {e}", cmd.get_program()))
}

#[cfg(windows)]
mod sys {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx,
    };
    use windows_sys::Win32::UI::Shell::{
        OAIF_ALLOW_REGISTRATION, OAIF_EXEC, OAIF_REGISTER_EXT, OPENASINFO, SHOpenWithDialog,
        ShellExecuteW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    /// The shell wants COM on the calling thread (some handlers use it).
    fn init_com() {
        // SAFETY: no reserved pointer; a second call on a thread is harmless.
        unsafe {
            CoInitializeEx(
                std::ptr::null(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
            );
        }
    }

    fn shell_execute(verb: &str, path: &Path) -> Result<(), String> {
        init_com();
        let verb = wide(verb.as_ref());
        let file = wide(path.as_os_str());
        let dir = path.parent().map(|d| wide(d.as_os_str()));
        // SAFETY: every string is NUL-terminated and outlives the call.
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                dir.as_ref().map_or(std::ptr::null(), |d| d.as_ptr()),
                SW_SHOWNORMAL,
            )
        } as isize;
        // Values above 32 mean success; the rest are SE_ERR_* codes.
        match result {
            r if r > 32 => Ok(()),
            2 => Err("the file was not found".into()),
            3 => Err("the path was not found".into()),
            5 => Err("access was denied (or the admin prompt was declined)".into()),
            31 => Err("no app is set to open this kind of file".into()),
            r => Err(format!("Windows could not open it (code {r})")),
        }
    }

    pub fn open(path: &Path) -> Result<(), String> {
        shell_execute("open", path)
    }

    pub fn run_as_admin(path: &Path) -> Result<(), String> {
        shell_execute("runas", path)
    }

    pub fn open_with(path: &Path) -> Result<(), String> {
        init_com();
        let file = wide(path.as_os_str());
        let info = OPENASINFO {
            pcszFile: file.as_ptr(),
            pcszClass: std::ptr::null(),
            oaifInFlags: OAIF_ALLOW_REGISTRATION | OAIF_REGISTER_EXT | OAIF_EXEC,
        };
        // SAFETY: `info` and the string it points to live through the call.
        let hr = unsafe { SHOpenWithDialog(std::ptr::null_mut(), &info) };
        // Cancelling the dialog is not an error worth reporting.
        const CANCELLED: i32 = 0x800704C7_u32 as i32;
        if hr >= 0 || hr == CANCELLED {
            Ok(())
        } else {
            Err(format!("the Open with dialog failed (0x{:08X})", hr as u32))
        }
    }

    pub fn properties(path: &Path) -> Result<(), String> {
        init_com();
        let file = wide(path.as_os_str());
        // SAFETY: `file` is NUL-terminated and outlives the call; the shell
        // shows the dialog on its own thread.
        let ok = unsafe {
            windows_sys::Win32::UI::Shell::SHObjectProperties(
                std::ptr::null_mut(),
                windows_sys::Win32::UI::Shell::SHOP_FILEPATH as u32,
                file.as_ptr(),
                std::ptr::null(),
            )
        };
        if ok != 0 {
            Ok(())
        } else {
            Err("Windows could not show its properties".into())
        }
    }

    pub fn mount(path: &Path) -> Result<(), String> {
        shell_execute("mount", path)
    }

    pub fn format(root: &Path) -> Result<(), String> {
        use windows_sys::Win32::UI::Shell::{SHFMT_ID_DEFAULT, SHFormatDrive};
        let index = drive_index(root).ok_or("only a drive letter can be formatted")?;
        let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        if !may_format(index, &system) {
            return Err("Ferrite won't format the Windows drive".into());
        }
        // SAFETY: no owner window; Windows shows and runs its own dialog.
        let result = unsafe { SHFormatDrive(std::ptr::null_mut(), index, SHFMT_ID_DEFAULT, 0) };
        match result {
            // Cancelled (SHFMT_CANCEL) or done.
            0xFFFF_FFFE => Ok(()),
            0xFFFF_FFFF => Err("Windows could not format it".into()),
            0xFFFF_FFFD => Err("this drive can't be formatted".into()),
            _ => Ok(()),
        }
    }

    pub fn reveal(path: &Path) -> Result<(), String> {
        // explorer.exe parses its own command line: quote the path as-is.
        let mut cmd = Command::new("explorer.exe");
        cmd.raw_arg(format!("/select,\"{}\"", path.display()));
        spawn(cmd)
    }
}

#[cfg(target_os = "macos")]
mod sys {
    use super::*;

    pub fn open(path: &Path) -> Result<(), String> {
        spawn_open(&[path.as_os_str()])
    }

    pub fn open_with(_: &Path) -> Result<(), String> {
        // There is no command for the system's app chooser here.
        Err("Open with is not available on this system yet".into())
    }

    pub fn run_as_admin(_: &Path) -> Result<(), String> {
        Err("running as administrator is a Windows feature".into())
    }

    pub fn mount(_: &Path) -> Result<(), String> {
        Err("mounting disk images is only supported on Windows".into())
    }

    pub fn format(_: &Path) -> Result<(), String> {
        Err("formatting is only offered on Windows".into())
    }

    pub fn properties(_: &Path) -> Result<(), String> {
        Err("the Properties dialog is a Windows feature".into())
    }

    pub fn reveal(path: &Path) -> Result<(), String> {
        spawn_open(&["-R".as_ref(), path.as_os_str()])
    }

    fn spawn_open(args: &[&std::ffi::OsStr]) -> Result<(), String> {
        let mut cmd = Command::new("open");
        cmd.args(args);
        spawn(cmd)
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod sys {
    use super::*;

    pub fn open(path: &Path) -> Result<(), String> {
        let mut cmd = Command::new("xdg-open");
        cmd.arg(path);
        spawn(cmd)
    }

    pub fn open_with(_: &Path) -> Result<(), String> {
        // There is no command for the system's app chooser here.
        Err("Open with is not available on this system yet".into())
    }

    pub fn run_as_admin(_: &Path) -> Result<(), String> {
        Err("running as administrator is a Windows feature".into())
    }

    pub fn mount(_: &Path) -> Result<(), String> {
        Err("mounting disk images is only supported on Windows".into())
    }

    pub fn format(_: &Path) -> Result<(), String> {
        Err("formatting is only offered on Windows".into())
    }

    pub fn properties(_: &Path) -> Result<(), String> {
        Err("the Properties dialog is a Windows feature".into())
    }

    pub fn reveal(path: &Path) -> Result<(), String> {
        open(path.parent().unwrap_or(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_letters_and_disk_images() {
        assert_eq!(drive_index(Path::new(r"E:\")), Some(4));
        assert_eq!(drive_index(Path::new("a:")), Some(0));
        assert_eq!(drive_index(Path::new(r"E:\dir")), None);
        assert_eq!(drive_index(Path::new("/media/usb")), None);
        assert!(is_disk_image(Path::new("ubuntu.ISO")));
        assert!(is_disk_image(Path::new("disk.vhdx")));
        assert!(!is_disk_image(Path::new("notes.txt")));
    }

    #[test]
    fn the_windows_drive_is_never_offered_for_formatting() {
        assert!(!may_format(2, "C:"));
        assert!(!may_format(2, "c:"));
        assert!(may_format(4, "C:"));
        assert!(!may_format(4, "E:"));
    }

    #[test]
    fn strips_verbatim_prefixes() {
        assert_eq!(
            plain(Path::new(r"\\?\C:\a\b.txt")),
            Path::new(r"C:\a\b.txt")
        );
        assert_eq!(
            plain(Path::new(r"\\?\UNC\server\share\f")),
            Path::new(r"\\server\share\f")
        );
        assert_eq!(plain(Path::new("/home/me/f")), Path::new("/home/me/f"));
    }

    #[test]
    fn only_shortcuts_to_folders_open_inside() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("notes.txt");
        std::fs::write(&file, "x").unwrap();
        assert_eq!(folder_shortcut(&file), None);
        let broken = tmp.path().join("broken.lnk");
        std::fs::write(&broken, "garbage").unwrap();
        assert_eq!(folder_shortcut(&broken), None);
    }
}
