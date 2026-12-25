//! Network shares on Windows: `\\server` alone isn't a folder Windows can
//! list, so Ferrite asks the server for its shared folders and shows them
//! as one (`\\server` → `\\server\Public`, `\\server\Media`, ...). Going up
//! from a share's top folder leads back to its server.

use std::path::{Path, PathBuf};

use crate::entry::{Entry, EntryKind};

/// The server of a bare `\\server` (or `\\server\`) path.
pub fn server_root(path: &Path) -> Option<String> {
    if !cfg!(windows) {
        return None;
    }
    let text = path.to_string_lossy();
    let rest = text
        .strip_prefix(r"\\")
        .or_else(|| text.strip_prefix("//"))?;
    let rest = rest.trim_end_matches(['\\', '/']);
    let special = rest.starts_with('?') || rest.starts_with('.');
    (!rest.is_empty() && !special && !rest.contains(['\\', '/'])).then(|| rest.to_owned())
}

/// `\\server` for the top folder of a share (`\\server\share`), whose
/// parent Windows paths don't have.
pub fn share_parent(path: &Path) -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    let text = path.to_string_lossy();
    let rest = text.strip_prefix(r"\\")?;
    let rest = rest.trim_end_matches('\\');
    let mut parts = rest.split('\\');
    let (server, _share) = (parts.next()?, parts.next()?);
    let special = server.starts_with('?') || server.starts_with('.');
    (parts.next().is_none() && !server.is_empty() && !special)
        .then(|| PathBuf::from(format!(r"\\{server}")))
}

/// The shared folders of the server at `path` (a bare `\\server`), or
/// `None` when it isn't one. Talks to the network: call it on a worker.
pub fn list_server(path: &Path) -> Option<Result<Vec<Entry>, String>> {
    let server = server_root(path)?;
    Some(imp::shares(&server).map(|names| {
        names
            .into_iter()
            .map(|name| Entry {
                name,
                kind: EntryKind::Dir,
                size: 0,
                modified: None,
                hidden: false,
                system: false,
                is_symlink: false,
                cloud: Default::default(),
            })
            .collect()
    }))
}

#[cfg(not(windows))]
mod imp {
    pub fn shares(_: &str) -> Result<Vec<String>, String> {
        Err("network shares are listed on Windows only".into())
    }
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::NetworkManagement::NetManagement::{
        MAX_PREFERRED_LENGTH, NetApiBufferFree,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        NetShareEnum, SHARE_INFO_1, STYPE_DISKTREE, STYPE_SPECIAL,
    };

    pub fn shares(server: &str) -> Result<Vec<String>, String> {
        let name: Vec<u16> = format!(r"\\{server}").encode_utf16().chain([0]).collect();
        let mut buf: *mut u8 = std::ptr::null_mut();
        let (mut read, mut total, mut resume) = (0u32, 0u32, 0u32);
        // SAFETY: NUL-terminated server name; out pointers are valid. The
        // buffer Windows allocates is freed below.
        let status = unsafe {
            NetShareEnum(
                name.as_ptr(),
                1,
                &mut buf,
                MAX_PREFERRED_LENGTH,
                &mut read,
                &mut total,
                &mut resume,
            )
        };
        if status != 0 {
            if !buf.is_null() {
                // SAFETY: allocated by NetShareEnum.
                unsafe { NetApiBufferFree(buf as *const _) };
            }
            return Err(match status {
                5 => format!(r"\\{server} refused to list its shares (access denied)"),
                53 => format!(r"\\{server} can't be reached"),
                code => format!(r"couldn't list the shares of \\{server} (error {code})"),
            });
        }
        let mut names = Vec::new();
        if !buf.is_null() {
            // SAFETY: on success `buf` holds `read` SHARE_INFO_1 records
            // whose strings live in the same buffer.
            unsafe {
                let infos = std::slice::from_raw_parts(buf as *const SHARE_INFO_1, read as usize);
                for info in infos {
                    let kind = info.shi1_type;
                    if kind & 0xFF != STYPE_DISKTREE || kind & STYPE_SPECIAL != 0 {
                        continue;
                    }
                    let p = info.shi1_netname;
                    let len = (0..).take_while(|&i| *p.add(i) != 0).count();
                    names.push(String::from_utf16_lossy(std::slice::from_raw_parts(p, len)));
                }
                NetApiBufferFree(buf as *const _);
            }
        }
        names.sort_by_key(|n| n.to_lowercase());
        Ok(names)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servers_and_share_roots_are_recognized() {
        let server = |s: &str| server_root(Path::new(s));
        let parent = |s: &str| share_parent(Path::new(s));
        if cfg!(windows) {
            assert_eq!(server(r"\\nas").as_deref(), Some("nas"));
            assert_eq!(server(r"\\nas\").as_deref(), Some("nas"));
            assert_eq!(server(r"\\nas\media"), None);
            assert_eq!(server(r"\\?\C:\x"), None);
            assert_eq!(server(r"C:\x"), None);
            assert_eq!(parent(r"\\nas\media"), Some(PathBuf::from(r"\\nas")));
            assert_eq!(parent(r"\\nas\media\"), Some(PathBuf::from(r"\\nas")));
            assert_eq!(parent(r"\\nas\media\films"), None);
            assert_eq!(parent(r"\\?\UNC"), None);
        } else {
            assert_eq!(server("//nas"), None);
            assert_eq!(parent("//nas/media"), None);
        }
    }

    #[cfg(windows)]
    #[test]
    fn this_computer_lists_its_shares() {
        // Every Windows machine answers for itself, possibly with no shares.
        let result = imp::shares("localhost");
        if let Ok(names) = result {
            assert!(names.iter().all(|n| !n.ends_with('$')));
        }
    }
}
