//! Background work stays out of the way: walker threads run below normal
//! priority (the UI and other apps win the CPU; I/O priority is left
//! normal, since background I/O mode throttles too hard), and spinning
//! disks are walked by one thread so their heads don't thrash.

use std::path::Path;

/// Lowers the calling thread to below-normal priority (Windows; elsewhere
/// this does nothing).
pub fn lower_current_thread() {
    sys::lower_current_thread();
}

/// True if `path` is on a disk with a seek penalty (a hard disk). False
/// for SSDs, and when it can't be told.
pub fn has_seek_penalty(path: &Path) -> bool {
    sys::has_seek_penalty(path)
}

/// Threads for background walks: all cores but one (at least one).
pub fn background_threads() -> usize {
    std::thread::available_parallelism()
        .map_or(2, |n| n.get())
        .saturating_sub(1)
        .max(1)
}

#[cfg(windows)]
mod sys {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    };

    pub fn lower_current_thread() {
        // SAFETY: the pseudo-handle of the calling thread.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
    }

    const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
    const STORAGE_DEVICE_SEEK_PENALTY_PROPERTY: u32 = 7;
    const PROPERTY_STANDARD_QUERY: u32 = 0;

    pub fn has_seek_penalty(path: &Path) -> bool {
        // The volume of a drive-letter path: \\.\C:
        let text = path.to_string_lossy();
        let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
        let mut chars = text.chars();
        let (Some(letter), Some(':')) = (chars.next(), chars.next()) else {
            return false;
        };
        let device: Vec<u16> = std::ffi::OsStr::new(&format!(r"\\.\{letter}:"))
            .encode_wide()
            .chain([0])
            .collect();
        // STORAGE_PROPERTY_QUERY: PropertyId, QueryType, AdditionalParameters.
        let query: [u32; 3] = [
            STORAGE_DEVICE_SEEK_PENALTY_PROPERTY,
            PROPERTY_STANDARD_QUERY,
            0,
        ];
        // DEVICE_SEEK_PENALTY_DESCRIPTOR: Version, Size, IncursSeekPenalty.
        let mut answer = [0u32; 3];
        let mut returned = 0u32;
        // SAFETY: no access rights are asked for (no admin needed); the
        // buffers are the documented structs' sizes; the handle is closed.
        unsafe {
            let handle = CreateFileW(
                device.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            );
            if handle == INVALID_HANDLE_VALUE {
                return false;
            }
            let ok = DeviceIoControl(
                handle,
                IOCTL_STORAGE_QUERY_PROPERTY,
                query.as_ptr().cast(),
                std::mem::size_of_val(&query) as u32,
                answer.as_mut_ptr().cast(),
                std::mem::size_of_val(&answer) as u32,
                &mut returned,
                std::ptr::null_mut(),
            );
            CloseHandle(handle);
            ok != 0 && returned >= 9 && answer[2] & 0xFF != 0
        }
    }
}

#[cfg(not(windows))]
mod sys {
    use super::*;

    pub fn lower_current_thread() {}

    pub fn has_seek_penalty(_: &Path) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_a_core_free() {
        let n = background_threads();
        assert!(n >= 1);
        if let Ok(cores) = std::thread::available_parallelism() {
            assert!(n < cores.get() || cores.get() == 1);
        }
    }

    #[test]
    fn lowering_and_probing_are_safe() {
        std::thread::spawn(lower_current_thread).join().unwrap();
        // Unknown paths are simply "no seek penalty".
        assert!(!has_seek_penalty(Path::new("relative/path")));
        let _ = has_seek_penalty(&std::env::temp_dir());
    }
}
