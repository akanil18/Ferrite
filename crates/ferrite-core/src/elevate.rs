//! When a file operation fails for lack of rights: say why, and (Windows)
//! run it again as administrator.
//!
//! [`problem`] reads a failure: access denied, or a file in use by another
//! program ([`who_holds`] names it through the Restart Manager).
//! [`run_elevated`] starts Ferrite itself with [`HELPER_FLAG`] through the
//! UAC prompt; that process runs the batch ([`helper_main`]) and exits. The
//! operations travel on the command line, not in a file another program
//! could change before the elevated process reads it.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::ops::Op;

pub const SUPPORTED: bool = cfg!(windows);

/// The first argument of the elevated helper process.
pub const HELPER_FLAG: &str = "--ferrite-elevated-ops";

/// Longest command line Windows accepts, less room for the program path.
const MAX_ARGS: usize = 30_000;

/// Why an operation failed, when it is something the user can act on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// No permission: retrying as administrator may work.
    Denied,
    /// Another program has the file open.
    InUse,
}

/// Classifies an operation's error message by its OS error code.
pub fn problem(message: &str) -> Option<Problem> {
    let code = message
        .rsplit("(os error ")
        .next()
        .filter(|_| message.contains("(os error "))
        .and_then(|rest| rest.split(')').next())
        .and_then(|n| n.trim().parse::<i32>().ok())?;
    match code {
        // ERROR_ACCESS_DENIED, ERROR_PRIVILEGE_NOT_HELD; EPERM, EACCES.
        5 | 1314 if cfg!(windows) => Some(Problem::Denied),
        1 | 13 if !cfg!(windows) => Some(Problem::Denied),
        // ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION.
        32 | 33 if cfg!(windows) => Some(Problem::InUse),
        _ => None,
    }
}

/// The paths an operation reads or writes, for [`who_holds`].
pub fn paths_of(op: &Op) -> Vec<PathBuf> {
    match op {
        Op::Copy { from, to } | Op::Move { from, to } => vec![from.clone(), to.clone()],
        Op::Zip { sources, dest } => sources.iter().chain([dest]).cloned().collect(),
        Op::Extract { archive, dest, .. } => vec![archive.clone(), dest.clone()],
        Op::Link { path, .. }
        | Op::Trash { path }
        | Op::Restore { path }
        | Op::CreateDir { path }
        | Op::RemoveDir { path }
        | Op::CreateFile { path, .. }
        | Op::SetAttributes { path, .. } => vec![path.clone()],
    }
}

#[derive(Serialize, Deserialize)]
struct Batch {
    ops: Vec<OpRecord>,
}

/// [`Op`] in a form TOML can carry.
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum OpRecord {
    Copy {
        from: PathBuf,
        to: PathBuf,
    },
    Move {
        from: PathBuf,
        to: PathBuf,
    },
    Trash {
        path: PathBuf,
    },
    Restore {
        path: PathBuf,
    },
    CreateDir {
        path: PathBuf,
    },
    RemoveDir {
        path: PathBuf,
    },
    Zip {
        sources: Vec<PathBuf>,
        dest: PathBuf,
    },
    CreateFile {
        path: PathBuf,
        template: Option<PathBuf>,
        data: Vec<u8>,
    },
    Link {
        target: PathBuf,
        path: PathBuf,
    },
    Extract {
        archive: PathBuf,
        inner: String,
        dest: PathBuf,
    },
    SetAttributes {
        path: PathBuf,
        to: (bool, bool),
        from: (bool, bool),
    },
}

impl From<&Op> for OpRecord {
    fn from(op: &Op) -> Self {
        let op = op.clone();
        match op {
            Op::Copy { from, to } => Self::Copy { from, to },
            Op::Move { from, to } => Self::Move { from, to },
            Op::Trash { path } => Self::Trash { path },
            Op::Restore { path } => Self::Restore { path },
            Op::CreateDir { path } => Self::CreateDir { path },
            Op::RemoveDir { path } => Self::RemoveDir { path },
            Op::Zip { sources, dest } => Self::Zip { sources, dest },
            Op::CreateFile {
                path,
                template,
                data,
            } => Self::CreateFile {
                path,
                template,
                data,
            },
            Op::Link { target, path } => Self::Link { target, path },
            Op::Extract {
                archive,
                inner,
                dest,
            } => Self::Extract {
                archive,
                inner,
                dest,
            },
            Op::SetAttributes { path, to, from } => Self::SetAttributes { path, to, from },
        }
    }
}

impl From<OpRecord> for Op {
    fn from(op: OpRecord) -> Self {
        match op {
            OpRecord::Copy { from, to } => Op::Copy { from, to },
            OpRecord::Move { from, to } => Op::Move { from, to },
            OpRecord::Trash { path } => Op::Trash { path },
            OpRecord::Restore { path } => Op::Restore { path },
            OpRecord::CreateDir { path } => Op::CreateDir { path },
            OpRecord::RemoveDir { path } => Op::RemoveDir { path },
            OpRecord::Zip { sources, dest } => Op::Zip { sources, dest },
            OpRecord::CreateFile {
                path,
                template,
                data,
            } => Op::CreateFile {
                path,
                template,
                data,
            },
            OpRecord::Link { target, path } => Op::Link { target, path },
            OpRecord::Extract {
                archive,
                inner,
                dest,
            } => Op::Extract {
                archive,
                inner,
                dest,
            },
            OpRecord::SetAttributes { path, to, from } => Op::SetAttributes { path, to, from },
        }
    }
}

/// `ops` as one command-line-safe argument (hex of TOML).
pub fn encode(ops: &[Op]) -> Result<String, String> {
    let batch = Batch {
        ops: ops.iter().map(OpRecord::from).collect(),
    };
    let text = toml::to_string(&batch).map_err(|e| e.to_string())?;
    let hex: String = text.bytes().map(|b| format!("{b:02x}")).collect();
    if hex.len() > MAX_ARGS {
        return Err("too many items to retry as administrator at once".into());
    }
    Ok(hex)
}

pub fn decode(arg: &str) -> Result<Vec<Op>, String> {
    let bytes = (0..arg.len())
        .step_by(2)
        .map(|i| {
            arg.get(i..i + 2)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        })
        .collect::<Option<Vec<u8>>>()
        .ok_or("damaged operation list")?;
    let text = String::from_utf8(bytes).map_err(|e| e.to_string())?;
    let batch: Batch = toml::from_str(&text).map_err(|e| e.to_string())?;
    Ok(batch.ops.into_iter().map(Op::from).collect())
}

/// In the elevated helper (`args` from `std::env::args`): runs the batch,
/// writes "ok" or the error to the result file, and returns the exit code.
/// `None` when this is not the helper.
pub fn helper_main(args: &[String]) -> Option<i32> {
    if args.get(1).map(String::as_str) != Some(HELPER_FLAG) {
        return None;
    }
    let (Some(ops), Some(result)) = (args.get(2), args.get(3)) else {
        return Some(2);
    };
    let outcome = decode(ops).and_then(|ops| {
        crate::ops::execute(&ops, &crate::ops::SystemTrash).map_err(|e| e.to_string())
    });
    let text = match &outcome {
        Ok(()) => "ok".to_owned(),
        Err(e) => e.clone(),
    };
    let _ = std::fs::write(result, text);
    Some(i32::from(outcome.is_err()))
}

/// Runs `ops` in an elevated copy of Ferrite (shows the UAC prompt) and
/// waits for it. Call off the UI thread.
pub fn run_elevated(ops: &[Op]) -> Result<(), String> {
    imp::run_elevated(ops)
}

#[cfg(windows)]
pub use imp::{Elevated, start};

/// Names of the programs that have any of `paths` open (Windows).
pub fn who_holds(paths: &[PathBuf]) -> Vec<String> {
    imp::who_holds(paths)
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub fn run_elevated(_: &[Op]) -> Result<(), String> {
        Err("running as administrator is only supported on Windows".into())
    }

    pub fn who_holds(_: &[PathBuf]) -> Vec<String> {
        Vec::new()
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

    use windows_sys::Win32::Foundation::{ERROR_CANCELLED, GetLastError, WAIT_OBJECT_0};
    use windows_sys::Win32::System::RestartManager::{
        CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RmEndSession, RmGetList, RmRegisterResources,
        RmStartSession,
    };
    use windows_sys::Win32::System::Threading::{GetProcessId, INFINITE, WaitForSingleObject};
    use windows_sys::Win32::UI::Shell::{
        SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

    /// An elevated copy of Ferrite that was started.
    pub struct Elevated(OwnedHandle);

    impl Elevated {
        /// Its process id; 0 if unknown.
        pub fn id(&self) -> u32 {
            // SAFETY: the handle is open.
            unsafe { GetProcessId(self.0.as_raw_handle()) }
        }

        pub fn has_exited(&self) -> bool {
            self.wait_for(0)
        }

        fn wait_for(&self, millis: u32) -> bool {
            // SAFETY: the handle is open.
            unsafe { WaitForSingleObject(self.0.as_raw_handle(), millis) == WAIT_OBJECT_0 }
        }
    }

    /// Starts Ferrite with `params` through the UAC prompt.
    pub fn start(params: &str) -> Result<Elevated, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let verb = wide("runas".as_ref());
        let file = wide(exe.as_os_str());
        let params = wide(params.as_ref());
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: verb.as_ptr(),
            lpFile: file.as_ptr(),
            lpParameters: params.as_ptr(),
            nShow: SW_HIDE,
            ..Default::default()
        };
        // SAFETY: every string is NUL-terminated and outlives the call.
        if unsafe { ShellExecuteExW(&mut info) } == 0 {
            // SAFETY: no arguments.
            let code = unsafe { GetLastError() };
            return Err(if code == ERROR_CANCELLED {
                "the administrator prompt was declined".into()
            } else {
                format!("couldn't start as administrator (error {code})")
            });
        }
        if info.hProcess.is_null() {
            return Err("couldn't follow the administrator helper".into());
        }
        // SAFETY: the process handle we asked for, owned by us.
        Ok(Elevated(unsafe {
            OwnedHandle::from_raw_handle(info.hProcess)
        }))
    }

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain([0]).collect()
    }

    pub fn run_elevated(ops: &[Op]) -> Result<(), String> {
        if cfg!(test) {
            return Err("tests never show the administrator prompt".into());
        }
        let arg = encode(ops)?;
        let result = std::env::temp_dir().join(format!(
            "ferrite-elevated-{}-{}.txt",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = std::fs::remove_file(&result);
        let params = format!("{HELPER_FLAG} {arg} \"{}\"", result.display());
        start(&params)?.wait_for(INFINITE);
        let text = std::fs::read_to_string(&result)
            .unwrap_or_else(|_| "the administrator helper didn't report back".into());
        let _ = std::fs::remove_file(&result);
        match text.trim() {
            "ok" => Ok(()),
            other => Err(other.to_owned()),
        }
    }

    pub fn who_holds(paths: &[PathBuf]) -> Vec<String> {
        let files: Vec<Vec<u16>> = paths
            .iter()
            .filter(|p| p.is_file())
            .take(64)
            .map(|p| wide(p.as_os_str()))
            .collect();
        if files.is_empty() {
            return Vec::new();
        }
        let ptrs: Vec<*const u16> = files.iter().map(|f| f.as_ptr()).collect();
        let mut session = 0u32;
        let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
        // SAFETY: out pointers are valid; the key buffer has room for the
        // key and its NUL.
        if unsafe { RmStartSession(&mut session, 0, key.as_mut_ptr()) } != 0 {
            return Vec::new();
        }
        let mut names = Vec::new();
        // SAFETY: `ptrs` point at NUL-terminated paths alive for the call;
        // the info buffer and its length match.
        unsafe {
            let registered = RmRegisterResources(
                session,
                ptrs.len() as u32,
                ptrs.as_ptr(),
                0,
                std::ptr::null(),
                0,
                std::ptr::null(),
            );
            if registered == 0 {
                let mut infos = vec![RM_PROCESS_INFO::default(); 16];
                let mut needed = 0u32;
                let mut count = infos.len() as u32;
                let mut reasons = 0u32;
                if RmGetList(
                    session,
                    &mut needed,
                    &mut count,
                    infos.as_mut_ptr(),
                    &mut reasons,
                ) == 0
                {
                    for info in &infos[..count as usize] {
                        let raw = &info.strAppName;
                        let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
                        let name = String::from_utf16_lossy(&raw[..end]);
                        if !name.is_empty() && !names.contains(&name) {
                            names.push(name);
                        }
                    }
                }
            }
            RmEndSession(session);
        }
        names
    }
}

/// "in use by Word" / "in use by another program".
pub fn in_use_text(holders: &[String]) -> String {
    match holders {
        [] => "it is open in another program".to_owned(),
        [one] => format!("it is open in {one}"),
        many => format!("it is open in {}", many.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_are_read_by_their_os_code() {
        let code = |n: i32| format!("Move a to b: Access is denied. (os error {n})");
        if cfg!(windows) {
            assert_eq!(problem(&code(5)), Some(Problem::Denied));
            assert_eq!(problem(&code(32)), Some(Problem::InUse));
        } else {
            assert_eq!(problem(&code(13)), Some(Problem::Denied));
        }
        assert_eq!(problem(&code(2)), None);
        assert_eq!(problem("no code here"), None);
    }

    #[test]
    fn operations_survive_the_command_line() {
        let ops = vec![
            Op::Copy {
                from: PathBuf::from(r"C:\a b\x.txt"),
                to: PathBuf::from(r"C:\Program Files\x.txt"),
            },
            Op::CreateFile {
                path: PathBuf::from("/n.txt"),
                template: None,
                data: vec![0, 255, 10],
            },
            Op::SetAttributes {
                path: PathBuf::from("/s"),
                to: (true, false),
                from: (false, false),
            },
            Op::Trash {
                path: PathBuf::from("/t"),
            },
        ];
        let arg = encode(&ops).unwrap();
        assert!(arg.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(decode(&arg).unwrap(), ops);
        assert!(decode("zz").is_err());
    }

    #[test]
    fn the_helper_runs_only_with_its_flag() {
        assert_eq!(helper_main(&["ferrite".into(), "C:\\x".into()]), None);
        assert_eq!(
            helper_main(&["ferrite".into(), HELPER_FLAG.into()]),
            Some(2)
        );
        // A real run: create a folder, report "ok".
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("made");
        let result = tmp.path().join("result.txt");
        let ops = [Op::CreateDir { path: dir.clone() }];
        let args = [
            "ferrite".to_owned(),
            HELPER_FLAG.to_owned(),
            encode(&ops).unwrap(),
            result.display().to_string(),
        ];
        assert_eq!(helper_main(&args), Some(0));
        assert!(dir.is_dir());
        assert_eq!(std::fs::read_to_string(&result).unwrap(), "ok");
    }

    #[test]
    fn in_use_names_the_programs() {
        assert_eq!(in_use_text(&["Word".into()]), "it is open in Word");
        assert!(in_use_text(&[]).contains("another program"));
    }

    #[cfg(windows)]
    #[test]
    fn restart_manager_names_this_test_for_an_open_file() {
        use std::io::Write;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("held.txt");
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(b"x").unwrap();
        let holders = who_holds(std::slice::from_ref(&path));
        drop(file);
        assert!(!holders.is_empty(), "the test process holds it");
    }
}
