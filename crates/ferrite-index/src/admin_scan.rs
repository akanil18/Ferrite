//! Scanning a drive as administrator (Windows, feature `mft`).
//!
//! Reading a drive's file table needs administrator rights, which Ferrite
//! itself never has. It starts a second copy of itself with [`HELPER_FLAG`]
//! through the UAC prompt; that copy reads the table ([`crate::mft`]),
//! sends the index back through a named pipe and exits.
//!
//! The helper takes only a drive letter and a pipe name. It opens the drive
//! for reading, never writes a file, and doesn't let the pipe's owner act
//! in its name. Ferrite checks that it is the helper that connected.

pub const SUPPORTED: bool = cfg!(all(windows, feature = "mft"));

/// The first argument of the elevated helper process.
pub const HELPER_FLAG: &str = "--ferrite-scan-drive";

/// In the elevated helper (`args` from `std::env::args`): reads the drive,
/// sends the result and returns the exit code. `None` when this is not the
/// helper.
pub fn helper_main(args: &[String]) -> Option<i32> {
    if args.get(1).map(String::as_str) != Some(HELPER_FLAG) {
        return None;
    }
    let (Some(drive), Some(pipe)) = (args.get(2), args.get(3)) else {
        return Some(2);
    };
    Some(imp::help(drive, pipe))
}

pub(crate) use imp::read;

#[cfg(not(all(windows, feature = "mft")))]
mod imp {
    use crate::crawl::CrawlOptions;
    use crate::save::Saved;
    use ferrite_core::jobs::CancelToken;

    pub fn help(_: &str, _: &str) -> i32 {
        2
    }

    pub fn read(
        _: &CrawlOptions,
        _: &CancelToken,
        _: &mut dyn FnMut(u64, u64),
    ) -> Result<Saved, String> {
        Err("scanning as administrator is only supported on Windows".into())
    }
}

#[cfg(all(windows, feature = "mft"))]
mod imp {
    use std::fs::File;
    use std::hash::{BuildHasher, Hasher, RandomState};
    use std::io::{BufReader, Read, Write};
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::path::Path;
    use std::time::Duration;

    use ferrite_core::elevate;
    use ferrite_core::jobs::CancelToken;
    use windows_sys::Win32::Foundation::{
        ERROR_NO_DATA, ERROR_PIPE_CONNECTED, GetLastError, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_NOWAIT,
        PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
        SetNamedPipeHandleState,
    };

    use super::HELPER_FLAG;
    use crate::crawl::CrawlOptions;
    use crate::save::{self, Saved};
    use crate::{mft, scan};

    /// What the helper sends: any number of `PROGRESS` with two numbers,
    /// then one of the others with everything up to the end.
    const PROGRESS: u8 = b'P';
    const FAILED: u8 = b'E';
    const INDEX: u8 = b'D';

    const BUFFER: u32 = 1 << 20;

    /// The pipe's path. The name comes from the command line, so nothing
    /// but a plain name is accepted.
    fn pipe_path(name: &str) -> Option<String> {
        let plain = !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric());
        plain.then(|| format!(r"\\.\pipe\ferrite-scan-{name}"))
    }

    fn root_of(drive: &str) -> Option<String> {
        let letter = drive.len() == 1 && drive.as_bytes()[0].is_ascii_alphabetic();
        letter.then(|| format!("{drive}:\\"))
    }

    pub fn help(drive: &str, pipe: &str) -> i32 {
        let (Some(root), Some(path)) = (root_of(drive), pipe_path(pipe)) else {
            return 2;
        };
        // The pipe's owner may learn who we are, not act as us.
        let pipe = std::fs::OpenOptions::new()
            .write(true)
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(path);
        let Ok(pipe) = pipe else { return 3 };
        i32::from(send(&root, &pipe).is_err())
    }

    fn send(root: &str, mut pipe: &File) -> std::io::Result<()> {
        let read = mft::read_drive(root, |files, bytes| {
            let mut message = vec![PROGRESS];
            message.extend(files.to_le_bytes());
            message.extend(bytes.to_le_bytes());
            // Fails when the scan was cancelled.
            pipe.write_all(&message).is_ok()
        });
        match read {
            Ok(index) => {
                let saved = Saved {
                    index,
                    ..Saved::default()
                };
                pipe.write_all(&[INDEX])?;
                save::write(pipe, &scan::options(Path::new(root)), &saved)
            }
            Err(err) => {
                pipe.write_all(&[FAILED])?;
                pipe.write_all(err.to_string().as_bytes())
            }
        }
    }

    fn receive(
        pipe: impl Read,
        options: &CrawlOptions,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<Saved, String> {
        let stopped = |e: std::io::Error| format!("the administrator helper stopped: {e}");
        let mut pipe = BufReader::with_capacity(BUFFER as usize, pipe);
        loop {
            let mut kind = [0];
            pipe.read_exact(&mut kind).map_err(stopped)?;
            let mut rest = Vec::new();
            match kind[0] {
                PROGRESS => {
                    let mut numbers = [0; 16];
                    pipe.read_exact(&mut numbers).map_err(stopped)?;
                    let (numbers, _) = numbers.as_chunks::<8>();
                    let [files, bytes] = [0, 1].map(|i| u64::from_le_bytes(numbers[i]));
                    if !progress(files, bytes) {
                        return Err("cancelled".into());
                    }
                }
                FAILED => {
                    pipe.take(4096).read_to_end(&mut rest).map_err(stopped)?;
                    return Err(String::from_utf8_lossy(&rest).into_owned());
                }
                INDEX => {
                    pipe.read_to_end(&mut rest).map_err(stopped)?;
                    return save::parse(&rest, options)
                        .ok_or_else(|| "the administrator helper sent a damaged index".into());
                }
                _ => return Err("the administrator helper sent something unknown".into()),
            }
        }
    }

    struct Pipe(File);

    impl Pipe {
        /// A new pipe only one program on this computer can connect to.
        fn new(name: &str) -> Result<Self, String> {
            let path = pipe_path(name).ok_or("bad pipe name")?;
            let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
            // SAFETY: the name is NUL-terminated and outlives the call.
            let handle = unsafe {
                CreateNamedPipeW(
                    wide.as_ptr(),
                    // Changing its mode later needs write access too.
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_REJECT_REMOTE_CLIENTS | PIPE_NOWAIT,
                    1,
                    0,
                    BUFFER,
                    0,
                    std::ptr::null(),
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                return Err(std::io::Error::last_os_error().to_string());
            }
            // SAFETY: we own the handle just opened; `File` closes it.
            Ok(Self(unsafe { File::from_raw_handle(handle) }))
        }

        /// Waits for process `helper` to connect, while `wait` says to.
        fn connected(self, helper: u32, wait: impl Fn() -> bool) -> Result<File, String> {
            let handle = self.0.as_raw_handle();
            loop {
                // Asked first: it may connect just before it exits.
                let waiting = wait();
                // SAFETY: the pipe is open and not for overlapped use. It
                // was made with PIPE_NOWAIT, so this returns at once.
                let connected = unsafe {
                    ConnectNamedPipe(handle, std::ptr::null_mut()) == 0
                        // The latter: it wrote its answer and left already.
                        && matches!(GetLastError(), ERROR_PIPE_CONNECTED | ERROR_NO_DATA)
                };
                if connected {
                    break;
                }
                if !waiting {
                    return Err("the administrator helper didn't answer".into());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            let mut client = 0;
            // From here on reads wait for data.
            let mode = PIPE_READMODE_BYTE | PIPE_WAIT;
            // SAFETY: the pipe is open; the pointers are valid or null.
            let ready = unsafe {
                GetNamedPipeClientProcessId(handle, &mut client) != 0
                    && SetNamedPipeHandleState(handle, &mode, std::ptr::null(), std::ptr::null())
                        != 0
            };
            if !ready {
                return Err(std::io::Error::last_os_error().to_string());
            }
            if client != helper {
                return Err("another program answered for the administrator helper".into());
            }
            Ok(self.0)
        }
    }

    /// Scans the one root of `options`, which has to be a drive. Shows the
    /// UAC prompt and waits.
    pub fn read(
        options: &CrawlOptions,
        stop: &CancelToken,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<Saved, String> {
        if cfg!(test) {
            return Err("tests never show the administrator prompt".into());
        }
        let root = options.roots[0].to_string_lossy();
        let drive = root.get(..1).unwrap_or_default();
        if root_of(drive).as_deref() != Some(&*root) {
            return Err("not a drive".into());
        }
        // Randomly seeded for each hasher.
        let random = || RandomState::new().build_hasher().finish();
        let name = format!("{:016x}{:016x}", random(), random());
        let pipe = Pipe::new(&name)?;
        let helper = elevate::start(&format!("{HELPER_FLAG} {drive} {name}"))?;
        let pipe = pipe.connected(helper.id(), || !stop.is_cancelled() && !helper.has_exited())?;
        receive(pipe, options, &mut |files, bytes| {
            progress(files, bytes);
            !stop.is_cancelled()
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::collections::BTreeMap;

        /// The real pipe and helper, in this process.
        fn through_the_pipe(drive: &str, name: &str) -> Result<Saved, String> {
            let pipe = Pipe::new(name).unwrap();
            assert!(Pipe::new(name).is_err(), "nobody else can take the name");
            let args = ["ferrite", HELPER_FLAG, drive, name].map(str::to_owned);
            let helper = std::thread::spawn(move || super::super::helper_main(&args));
            let pipe = pipe.connected(std::process::id(), || !helper.is_finished())?;
            let options = scan::options(Path::new(&format!("{drive}:\\")));
            let saved = receive(pipe, &options, &mut |_, _| true);
            assert_eq!(helper.join().unwrap(), Some(0));
            saved
        }

        #[test]
        fn errors_come_back_through_the_pipe() {
            let taken: Vec<char> = ferrite_core::drives::list()
                .iter()
                .filter_map(|d| d.root.to_string_lossy().chars().next())
                .collect();
            let free = ('E'..='Z').rev().find(|c| !taken.contains(c)).unwrap();
            let err = through_the_pipe(&free.to_string(), "errorstest").unwrap_err();
            assert!(err.contains("os error"), "{err}");
        }

        #[test]
        fn other_programs_and_silence_are_refused() {
            let pipe = Pipe::new("silencetest").unwrap();
            assert!(pipe.connected(1, || false).is_err());
            let pipe = Pipe::new("strangertest").unwrap();
            let path = pipe_path("strangertest").unwrap();
            let _client = std::fs::OpenOptions::new().write(true).open(path).unwrap();
            let err = pipe.connected(1, || true).unwrap_err();
            assert!(err.contains("another program"), "{err}");
        }

        #[test]
        fn takes_only_a_drive_letter_and_a_plain_name() {
            let run = |drive: &str, pipe: &str| {
                super::super::helper_main(&["ferrite", HELPER_FLAG, drive, pipe].map(str::to_owned))
            };
            assert_eq!(run("C:", "abc"), Some(2));
            assert_eq!(run(r"..\x", "abc"), Some(2));
            assert_eq!(run("C", r"..\x"), Some(2));
            assert_eq!(run("C", ""), Some(2));
            assert_eq!(super::super::helper_main(&["ferrite".into()]), None);
        }

        #[test]
        fn a_cut_off_answer_is_an_error() {
            let options = scan::options(Path::new("C:\\"));
            let mut seen = 0;
            let mut bytes = vec![PROGRESS];
            bytes.extend(7u64.to_le_bytes());
            bytes.extend(9u64.to_le_bytes());
            for tail in [&[][..], &[INDEX, 1, 2], b"?"] {
                let all = [&bytes[..], tail].concat();
                let result = receive(&all[..], &options, &mut |files, _| {
                    seen += files;
                    true
                });
                assert!(result.is_err());
            }
            assert_eq!(seen, 21);
        }

        /// Compares the file table with a folder walk on a real drive. CI
        /// makes one with hard links, sparse and compressed files; it needs
        /// administrator rights:
        /// `FERRITE_NTFS_DRIVE=V cargo test -p ferrite-index --features mft
        /// -- --ignored matches_a_walk`
        #[test]
        #[ignore = "needs an NTFS drive and administrator rights"]
        fn matches_a_walk_on_a_real_drive() {
            let drive = std::env::var("FERRITE_NTFS_DRIVE").unwrap();
            let root = root_of(&drive).unwrap();
            let start = std::time::Instant::now();
            let table = through_the_pipe(&drive, "realtest").unwrap().index;
            println!("file table: {:?}", start.elapsed());
            let start = std::time::Instant::now();
            let options = scan::options(Path::new(&root));
            let mut walked = crate::index::Index::default();
            crate::crawl::crawl(Path::new(&root), &options, &CancelToken::new(), |batch| {
                walked.extend(batch);
            });
            println!("walk: {:?}", start.elapsed());
            let list = |index: &crate::index::Index| -> BTreeMap<String, (bool, u64, i64)> {
                (0..index.len() as u32)
                    .filter_map(|id| index.get(id))
                    // Not even administrators can list this one.
                    .filter(|r| !r.path.contains("System Volume Information"))
                    .map(|r| {
                        let size = if r.path.contains("hardlink") {
                            0
                        } else {
                            r.size
                        };
                        // NTFS updates a folder's time in listings late.
                        let modified = if r.is_dir { 0 } else { r.modified };
                        (r.path.to_string(), (r.is_dir, size, modified))
                    })
                    .collect()
            };
            let (table_list, walk_list) = (list(&table), list(&walked));
            assert!(walk_list.len() > 100, "an empty drive proves nothing");
            for (path, entry) in &walk_list {
                assert_eq!(table_list.get(path), Some(entry), "{path}");
            }
            assert_eq!(table_list.len(), walk_list.len());
            // Each hard-linked file counts once.
            let links = |index: &crate::index::Index| -> Vec<u64> {
                (0..index.len() as u32)
                    .filter_map(|id| index.get(id))
                    .filter(|r| r.path.contains("hardlink"))
                    .map(|r| r.size)
                    .filter(|&s| s > 0)
                    .collect()
            };
            let (once, each) = (links(&table), links(&walked));
            assert_eq!(once.len(), 1, "{once:?}");
            assert_eq!(each, vec![once[0]; each.len()]);
            assert!(each.len() > 1);
        }
    }
}
