//! A quick question to a file server before listing a network folder: a
//! sleeping NAS or a dropped VPN otherwise keeps a `read_dir` blocked for
//! the system timeout (30–60 s).

use std::collections::HashMap;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

/// How long the server gets to answer.
pub const TIMEOUT: Duration = Duration::from_millis(1500);
/// How long an answer is remembered.
const REMEMBER: Duration = Duration::from_secs(10);
/// SMB.
const PORT: u16 = 445;

/// The server of a network path: `\\server\share\...` (also `\\?\UNC\...`)
/// or a drive letter mapped to a share.
pub fn server_of(path: &Path) -> Option<String> {
    let text = path.to_string_lossy();
    let unc = text.strip_prefix(r"\\?\UNC\").or_else(|| {
        text.strip_prefix(r"\\")
            .filter(|rest| !rest.starts_with(['?', '.']))
    });
    if let Some(rest) = unc {
        let server = rest.split(['\\', '/']).next().unwrap_or("");
        return (!server.is_empty()).then(|| server.to_owned());
    }
    mapped_server(&text)
}

#[cfg(windows)]
fn mapped_server(text: &str) -> Option<String> {
    use windows_sys::Win32::NetworkManagement::WNet::WNetGetConnectionW;
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    const DRIVE_REMOTE: u32 = 4;
    let text = text.strip_prefix(r"\\?\").unwrap_or(text);
    let bytes = text.as_bytes();
    if bytes.len() < 2 || bytes[1] != b':' || !bytes[0].is_ascii_alphabetic() {
        return None;
    }
    let root: Vec<u16> = format!("{}:\\", bytes[0] as char)
        .encode_utf16()
        .chain([0])
        .collect();
    // SAFETY: `root` is NUL-terminated.
    if unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_REMOTE {
        return None;
    }
    let local: Vec<u16> = format!("{}:", bytes[0] as char)
        .encode_utf16()
        .chain([0])
        .collect();
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `local` is NUL-terminated and `len` is `buf`'s size.
    let status = unsafe { WNetGetConnectionW(local.as_ptr(), buf.as_mut_ptr(), &mut len) };
    if status != 0 {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let remote = String::from_utf16_lossy(&buf[..end]);
    server_of(Path::new(&remote))
}

#[cfg(not(windows))]
fn mapped_server(_text: &str) -> Option<String> {
    None
}

static ANSWERS: LazyLock<Mutex<HashMap<String, (Instant, bool)>>> = LazyLock::new(Mutex::default);

/// Whether `server` answers on the SMB port within [`TIMEOUT`]. Name
/// lookup runs on a helper thread, so this never takes much longer.
pub fn reachable(server: &str) -> bool {
    if let Ok(answers) = ANSWERS.lock()
        && let Some(&(when, ok)) = answers.get(server)
        && when.elapsed() < REMEMBER
    {
        return ok;
    }
    let ok = probe(server, PORT, TIMEOUT);
    if let Ok(mut answers) = ANSWERS.lock() {
        answers.insert(server.to_owned(), (Instant::now(), ok));
    }
    ok
}

/// Forgets earlier answers (Retry).
pub fn forget(server: &str) {
    if let Ok(mut answers) = ANSWERS.lock() {
        answers.remove(server);
    }
}

fn probe(server: &str, port: u16, timeout: Duration) -> bool {
    let (tx, rx) = crossbeam_channel::bounded(1);
    let host = server.to_owned();
    let spawned = std::thread::Builder::new()
        .name("ferrite-netprobe".into())
        .spawn(move || {
            let start = Instant::now();
            let ok = (host.as_str(), port).to_socket_addrs().is_ok_and(|addrs| {
                addrs.into_iter().any(|addr| {
                    let left = timeout.saturating_sub(start.elapsed());
                    !left.is_zero() && TcpStream::connect_timeout(&addr, left).is_ok()
                })
            });
            let _ = tx.send(ok);
        });
    if spawned.is_err() {
        return true; // can't ask: let the listing try
    }
    rx.recv_timeout(timeout + Duration::from_millis(100))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_server_of_network_paths() {
        let s = |p: &str| server_of(Path::new(p));
        assert_eq!(s(r"\\nas\share\photos"), Some("nas".into()));
        assert_eq!(s(r"\\?\UNC\nas\share"), Some("nas".into()));
        assert_eq!(s(r"\\?\C:\Users"), None);
        assert_eq!(s(r"\\.\pipe\x"), None);
        assert_eq!(s("/home/me"), None);
        if cfg!(windows) {
            assert_eq!(s(r"C:\Windows"), None, "a local drive");
        }
    }

    #[test]
    fn probes_answer_quickly() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(probe("127.0.0.1", port, TIMEOUT));
        drop(listener);
        // A name that doesn't resolve, and a port nobody listens on.
        let start = Instant::now();
        assert!(!probe(
            "ferrite-no-such-host.invalid",
            PORT,
            Duration::from_millis(500)
        ));
        assert!(!probe("127.0.0.1", port, Duration::from_millis(500)));
        assert!(start.elapsed() < Duration::from_secs(3));
    }
}
