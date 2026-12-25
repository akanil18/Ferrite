//! One Ferrite per user: a second launch hands its folder to the running
//! window (which opens it in a new tab) and exits. The channel is a named
//! pipe on Windows and a Unix socket elsewhere; its name includes a hash
//! of the config dir, so test and debug runs with their own config dir
//! never talk to the user's Ferrite.

use std::io::{Read, Write};
use std::path::Path;

/// The channel name for this user, config dir and executable.
pub fn name(config_dir: Option<&Path>) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    config_dir.hash(&mut hasher);
    // Debug and release builds (or two installs) each keep their own.
    std::env::current_exe().ok().hash(&mut hasher);
    std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_default()
        .hash(&mut hasher);
    format!("ferrite-{:016x}", hasher.finish())
}

/// Sends `line` to a running Ferrite. False when none is listening.
pub fn send(name: &str, line: &str) -> bool {
    match imp::connect(name) {
        Some(mut stream) => stream.write_all(line.as_bytes()).is_ok(),
        None => false,
    }
}

/// Listens on a thread; `on_line` gets each message. False when the
/// channel can't be made (another Ferrite owns it).
pub fn serve(name: &str, on_line: impl Fn(String) + Send + 'static) -> bool {
    imp::serve(name, Box::new(on_line))
}

/// Reads one message (a client writes it, then closes).
fn read_message(stream: impl Read) -> Option<String> {
    let mut text = String::new();
    stream.take(64 * 1024).read_to_string(&mut text).ok()?;
    (!text.is_empty()).then_some(text)
}

#[cfg(windows)]
mod imp {
    use std::fs::File;
    use std::os::windows::io::FromRawHandle;

    use windows_sys::Win32::Foundation::{
        ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GetLastError, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
        PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
    };

    fn path(name: &str) -> String {
        format!(r"\\.\pipe\{name}")
    }

    pub fn connect(name: &str) -> Option<File> {
        let open = || std::fs::OpenOptions::new().write(true).open(path(name));
        let mut pipe = open();
        // Busy (another launch is talking to it): wait for a free instance.
        for _ in 0..3 {
            match &pipe {
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                    let wide: Vec<u16> = path(name).encode_utf16().chain([0]).collect();
                    // SAFETY: a NUL-terminated pipe name.
                    unsafe { WaitNamedPipeW(wide.as_ptr(), 1000) };
                    pipe = open();
                }
                _ => break,
            }
        }
        let pipe = pipe.ok()?;
        // Lets the running Ferrite bring its window to the front.
        // SAFETY: plain call, no pointers.
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(
                windows_sys::Win32::UI::WindowsAndMessaging::ASFW_ANY,
            )
        };
        Some(pipe)
    }

    fn create(name: &str, first: bool) -> Option<File> {
        let wide: Vec<u16> = path(name).encode_utf16().chain([0]).collect();
        let first_flag = if first {
            FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            0
        };
        // SAFETY: NUL-terminated name; default security (this user).
        let handle = unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                PIPE_ACCESS_INBOUND | first_flag,
                PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                0,
                64 * 1024,
                0,
                std::ptr::null(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        // SAFETY: a fresh handle we own; `File` closes it.
        Some(unsafe { File::from_raw_handle(handle) })
    }

    pub fn serve(name: &str, on_line: Box<dyn Fn(String) + Send>) -> bool {
        // The first instance claims the name, so a second Ferrite can't.
        let Some(first) = create(name, true) else {
            return false;
        };
        let name = name.to_owned();
        std::thread::Builder::new()
            .name("ferrite-instance".into())
            .spawn(move || {
                let mut pipe = Some(first);
                loop {
                    let Some(server) = pipe.take().or_else(|| create(&name, false)) else {
                        return;
                    };
                    use std::os::windows::io::AsRawHandle;
                    let handle = server.as_raw_handle();
                    // SAFETY: our pipe handle; blocks until a client comes.
                    let connected = unsafe { ConnectNamedPipe(handle, std::ptr::null_mut()) } != 0;
                    // A client that wrote and closed before we waited
                    // leaves its message readable (ERROR_NO_DATA).
                    let error = if connected {
                        0
                    } else {
                        unsafe { GetLastError() }
                    };
                    let ok = connected || error == ERROR_PIPE_CONNECTED || error == ERROR_NO_DATA;
                    // The next instance exists before this one closes, so a
                    // launch never finds the name missing.
                    pipe = create(&name, false);
                    match ok.then(|| super::read_message(&server)).flatten() {
                        Some(text) => on_line(text),
                        None if !ok => std::thread::sleep(std::time::Duration::from_millis(50)),
                        None => {}
                    }
                    drop(server); // closes this instance; the next is made above
                }
            })
            .is_ok()
    }
}

#[cfg(unix)]
mod imp {
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;

    fn path(name: &str) -> PathBuf {
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        dir.join(format!("{name}.sock"))
    }

    pub fn connect(name: &str) -> Option<UnixStream> {
        UnixStream::connect(path(name)).ok()
    }

    pub fn serve(name: &str, on_line: Box<dyn Fn(String) + Send>) -> bool {
        let path = path(name);
        if connect(name).is_some() {
            return false; // another Ferrite is listening
        }
        let _ = std::fs::remove_file(&path); // left by a crash
        let Ok(listener) = UnixListener::bind(&path) else {
            return false;
        };
        std::thread::Builder::new()
            .name("ferrite-instance".into())
            .spawn(move || {
                for stream in listener.incoming().flatten() {
                    if let Some(text) = super::read_message(stream) {
                        on_line(text);
                    }
                }
            })
            .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_differ_by_config_dir() {
        let a = name(Some(Path::new("/a")));
        assert_ne!(a, name(Some(Path::new("/b"))));
        assert_eq!(a, name(Some(Path::new("/a"))));
        assert!(a.starts_with("ferrite-"));
    }

    #[test]
    fn a_second_launch_reaches_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let channel = name(Some(dir.path()));
        assert!(!send(&channel, "nobody listens"));
        let (tx, rx) = crossbeam_channel::unbounded();
        assert!(serve(&channel, move |line| {
            let _ = tx.send(line);
        }));
        // Only one Ferrite owns the channel.
        assert!(!serve(&channel, |_| {}));
        for message in ["/one\t", "/two\t/two/x"] {
            assert!(send(&channel, message));
            let got = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
            assert_eq!(got, message);
        }
    }
}
