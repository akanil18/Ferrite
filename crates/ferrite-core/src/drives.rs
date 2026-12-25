//! Mounted drives and volumes with their free and used space. Reading them
//! can wait on slow devices, so call [`list`] off the UI thread.

use std::path::PathBuf;

/// What kind of device a drive is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Fixed,
    Removable,
    Network,
    Optical,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Drive {
    /// Where it is mounted: `C:\` on Windows, `/` or `/media/usb` elsewhere.
    pub root: PathBuf,
    /// Volume label; may be empty.
    pub label: String,
    /// File system name ("NTFS", "ext4", "apfs").
    pub fs: String,
    pub kind: Kind,
    pub total: u64,
    pub free: u64,
}

impl Drive {
    pub fn used(&self) -> u64 {
        self.total.saturating_sub(self.free)
    }

    /// Used share of the drive, 0.0 to 1.0.
    pub fn fill(&self) -> f32 {
        if self.total == 0 {
            0.0
        } else {
            (self.used() as f64 / self.total as f64) as f32
        }
    }

    /// "Windows (C:)", "usb", or the mount point.
    pub fn title(&self) -> String {
        let root = self.root.to_string_lossy();
        let short = root.trim_end_matches(['\\', '/']);
        match (self.label.is_empty(), cfg!(windows)) {
            (true, true) => format!("Local Disk ({short})"),
            (false, true) => format!("{} ({short})", self.label),
            (true, false) => root.into_owned(),
            (false, false) => format!("{} ({root})", self.label),
        }
    }
}

/// Every mounted drive, in drive-letter or mount order. Drives that can't
/// be read (an empty card reader) are left out.
pub fn list() -> Vec<Drive> {
    imp::list()
}

#[cfg(windows)]
mod imp {
    use super::{Drive, Kind};
    use std::path::PathBuf;
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDriveStringsW, GetVolumeInformationW,
    };
    use windows_sys::Win32::System::WindowsProgramming::{
        DRIVE_CDROM, DRIVE_REMOTE, DRIVE_REMOVABLE,
    };

    pub fn list() -> Vec<Drive> {
        let mut buf = [0u16; 512];
        // SAFETY: the buffer and its length match.
        let n = unsafe { GetLogicalDriveStringsW(buf.len() as u32, buf.as_mut_ptr()) } as usize;
        buf[..n.min(buf.len())]
            .split(|&c| c == 0)
            .filter(|r| !r.is_empty())
            .filter_map(drive)
            .collect()
    }

    fn drive(root: &[u16]) -> Option<Drive> {
        let wide: Vec<u16> = root.iter().copied().chain([0]).collect();
        let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
        // SAFETY: `wide` is NUL-terminated; the out pointers are valid.
        let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) };
        if ok == 0 {
            return None; // no media
        }
        let mut label = [0u16; 261];
        let mut fs = [0u16; 261];
        // SAFETY: buffers and lengths match; the other out values are
        // optional and passed as null.
        let named = unsafe {
            GetVolumeInformationW(
                wide.as_ptr(),
                label.as_mut_ptr(),
                label.len() as u32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                fs.as_mut_ptr(),
                fs.len() as u32,
            )
        } != 0;
        let text = |b: &[u16]| {
            let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
            String::from_utf16_lossy(&b[..end])
        };
        // SAFETY: `wide` is NUL-terminated.
        let kind = match unsafe { GetDriveTypeW(wide.as_ptr()) } {
            DRIVE_REMOVABLE => Kind::Removable,
            DRIVE_REMOTE => Kind::Network,
            DRIVE_CDROM => Kind::Optical,
            _ => Kind::Fixed,
        };
        Some(Drive {
            root: PathBuf::from(String::from_utf16_lossy(root)),
            label: if named { text(&label) } else { String::new() },
            fs: if named { text(&fs) } else { String::new() },
            kind,
            total,
            free: avail,
        })
    }
}

#[cfg(unix)]
mod imp {
    use super::{Drive, Kind};
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    /// `(mount point, file system)` of real (device-backed) mounts.
    fn mounts() -> Vec<(PathBuf, String)> {
        let mut out = vec![(PathBuf::from("/"), String::new())];
        if let Ok(text) = std::fs::read_to_string("/proc/self/mounts") {
            for line in text.lines() {
                let mut parts = line.split_whitespace();
                let (Some(dev), Some(at), Some(fs)) = (parts.next(), parts.next(), parts.next())
                else {
                    continue;
                };
                let at = at.replace("\\040", " ");
                let real = dev.starts_with("/dev/") && !dev.starts_with("/dev/loop");
                let network = matches!(fs, "nfs" | "nfs4" | "cifs" | "smb3" | "sshfs");
                if at == "/" {
                    out[0].1 = fs.to_owned();
                } else if real || network {
                    out.push((PathBuf::from(at), fs.to_owned()));
                }
            }
        } else if let Ok(read) = std::fs::read_dir("/Volumes") {
            // macOS: every volume shows up in /Volumes (one links to /).
            for entry in read.flatten() {
                let path = entry.path();
                let is_root = std::fs::canonicalize(&path).is_ok_and(|p| p == Path::new("/"));
                if !is_root {
                    out.push((path, String::new()));
                }
            }
        }
        out
    }

    // statvfs field types differ between Linux and macOS.
    #[allow(clippy::unnecessary_cast, clippy::useless_conversion)]
    pub fn list() -> Vec<Drive> {
        let mut seen = Vec::new();
        mounts()
            .into_iter()
            .filter_map(|(root, fs)| {
                let c = CString::new(root.as_os_str().as_bytes()).ok()?;
                // SAFETY: `c` is NUL-terminated and `st` is written by statvfs.
                let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
                if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
                    return None;
                }
                let block = st.f_frsize as u64;
                let total = st.f_blocks as u64 * block;
                if total == 0 || seen.contains(&root) {
                    return None;
                }
                seen.push(root.clone());
                let removable = root.starts_with("/media")
                    || root.starts_with("/run/media")
                    || root.starts_with("/Volumes");
                let network = matches!(fs.as_str(), "nfs" | "nfs4" | "cifs" | "smb3" | "sshfs");
                Some(Drive {
                    label: if root == Path::new("/") {
                        String::new()
                    } else {
                        root.file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default()
                    },
                    root,
                    fs,
                    kind: if network {
                        Kind::Network
                    } else if removable {
                        Kind::Removable
                    } else {
                        Kind::Fixed
                    },
                    total,
                    free: st.f_bavail as u64 * block,
                })
            })
            .collect()
    }
}

#[cfg(not(any(windows, unix)))]
mod imp {
    pub fn list() -> Vec<super::Drive> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_the_system_drive_with_space() {
        let drives = list();
        let system = drives
            .iter()
            .find(|d| std::env::temp_dir().starts_with(&d.root))
            .expect("the drive holding the temp folder");
        assert!(system.total > 0 && system.free <= system.total);
        assert!((0.0..=1.0).contains(&system.fill()));
        assert!(!system.title().is_empty());
    }

    #[test]
    fn titles_and_fill() {
        let d = Drive {
            root: PathBuf::from(if cfg!(windows) { "D:\\" } else { "/mnt/d" }),
            label: "Data".into(),
            total: 400,
            free: 100,
            ..Drive::default()
        };
        assert_eq!(d.used(), 300);
        assert!((d.fill() - 0.75).abs() < 1e-6);
        if cfg!(windows) {
            assert_eq!(d.title(), "Data (D:)");
        } else {
            assert_eq!(d.title(), "Data (/mnt/d)");
        }
    }
}
