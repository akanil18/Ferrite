//! System accessibility preferences.

/// Whether the system asks apps to reduce motion: on Windows, "Animation
/// effects" turned off in Settings › Accessibility. `FERRITE_REDUCE_MOTION`
/// (`1` or `0`) overrides it on every system. A system call, not disk I/O.
pub fn reduce_motion() -> bool {
    match std::env::var("FERRITE_REDUCE_MOTION").ok().as_deref() {
        Some("1" | "true") => true,
        Some("0" | "false") => false,
        _ => imp::reduce_motion(),
    }
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
    };

    pub fn reduce_motion() -> bool {
        let mut enabled: i32 = 1;
        // SAFETY: the out value is a BOOL, as this query expects.
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                (&mut enabled as *mut i32).cast(),
                0,
            )
        };
        ok != 0 && enabled == 0
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn reduce_motion() -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn answers_without_failing() {
        let _ = super::reduce_motion();
    }
}
