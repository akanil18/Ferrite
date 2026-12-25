//! Windows behavior for Ferrite's own title bar. Ferrite draws its chrome
//! itself (frameless window), so Windows doesn't know where the maximize
//! button is. [`install`] subclasses the window procedure to:
//! - answer `WM_NCHITTEST` with `HTMAXBUTTON` over our maximize button, so
//!   Windows 11 shows the Snap Layouts flyout on hover (clicks on it then
//!   arrive as non-client messages, which toggle maximize here);
//! - open the system menu (Restore, Move, Size, Minimize, Maximize, Close)
//!   for `Alt+Space`, and for [`show_system_menu`] (right-click on the
//!   title bar).
//!
//! Elsewhere every function is a no-op and [`SUPPORTED`] is false.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

pub const SUPPORTED: bool = cfg!(windows);

/// The maximize button in physical pixels relative to the client area
/// (left, top, right, bottom), as f32 bits; all zero when there is none.
static MAX_BUTTON: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
static HOVERED: AtomicBool = AtomicBool::new(false);
#[cfg_attr(not(windows), allow(dead_code))]
static PRESSED: AtomicBool = AtomicBool::new(false);

/// Where the maximize button is this frame, in points, with the scale.
pub fn set_max_button(rect: Option<[f32; 4]>, pixels_per_point: f32) {
    let px = rect.map_or([0.0; 4], |r| r.map(|v| v * pixels_per_point));
    for (slot, value) in MAX_BUTTON.iter().zip(px) {
        slot.store(value.to_bits(), Ordering::Relaxed);
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn max_button() -> [f32; 4] {
    MAX_BUTTON
        .each_ref()
        .map(|v| f32::from_bits(v.load(Ordering::Relaxed)))
}

/// Whether the pointer is over the maximize button (Windows reports it as
/// non-client, so egui doesn't see the hover).
pub fn max_button_hovered() -> bool {
    HOVERED.load(Ordering::Relaxed)
}

/// Whether `(x, y)` (client pixels) is on the button `rect`.
pub fn on_button(x: f32, y: f32, rect: [f32; 4]) -> bool {
    let [l, t, r, b] = rect;
    r > l && b > t && x >= l && x < r && y >= t && y < b
}

/// Subclasses the window `hwnd`; `repaint` is called when the hover over
/// the maximize button changes. Call once, on the window's thread.
pub fn install(hwnd: isize, repaint: Arc<dyn Fn() + Send + Sync>) -> bool {
    imp::install(hwnd, repaint)
}

/// The window given to [`install`], once it was (Windows).
#[cfg(windows)]
pub(crate) fn window() -> Option<isize> {
    imp::window()
}

/// Opens the system menu at the pointer (or the window's corner for
/// `None`) and runs the chosen command. Call on the window's thread.
pub fn show_system_menu(at_pointer: bool) {
    imp::show_system_menu(at_pointer);
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub fn install(_: isize, _: Arc<dyn Fn() + Send + Sync>) -> bool {
        false
    }

    pub fn show_system_menu(_: bool) {}
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::sync::OnceLock;
    use std::sync::atomic::AtomicIsize;

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TrackMouseEvent,
    };
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnableMenuItem, GWL_STYLE, GetCursorPos, GetSystemMenu, GetWindowLongPtrW, GetWindowRect,
        HTMAXBUTTON, IsZoomed, MF_BYCOMMAND, MF_ENABLED, MF_GRAYED, PostMessageW, SC_MAXIMIZE,
        SC_MOVE, SC_RESTORE, SC_SIZE, SW_MAXIMIZE, SW_RESTORE, SWP_FRAMECHANGED, SWP_NOMOVE,
        SWP_NOSIZE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, ShowWindow, TPM_RETURNCMD,
        TPM_RIGHTBUTTON, TrackPopupMenu, WM_MOUSEMOVE, WM_NCHITTEST, WM_NCLBUTTONDBLCLK,
        WM_NCLBUTTONDOWN, WM_NCLBUTTONUP, WM_NCMOUSELEAVE, WM_NCMOUSEMOVE, WM_SYSCHAR,
        WM_SYSCOMMAND, WM_SYSKEYDOWN, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_SYSMENU,
    };

    const VK_SPACE: usize = 0x20;
    const SUBCLASS_ID: usize = 0xFE77;

    static HWND_VALUE: AtomicIsize = AtomicIsize::new(0);
    static REPAINT: OnceLock<Arc<dyn Fn() + Send + Sync>> = OnceLock::new();

    pub fn window() -> Option<isize> {
        Some(HWND_VALUE.load(Ordering::Relaxed)).filter(|h| *h != 0)
    }

    fn set_hovered(on: bool) {
        if HOVERED.swap(on, Ordering::Relaxed) != on
            && let Some(repaint) = REPAINT.get()
        {
            repaint();
        }
    }

    pub fn install(hwnd: isize, repaint: Arc<dyn Fn() + Send + Sync>) -> bool {
        if HWND_VALUE.swap(hwnd, Ordering::Relaxed) != 0 {
            return true;
        }
        let _ = REPAINT.set(repaint);
        let window = hwnd as HWND;
        // SAFETY: `window` is our live top-level window and this runs on its
        // thread. The style bits add the system menu and the min/max boxes
        // (needed for Snap Layouts) without adding a visible frame.
        unsafe {
            let style = GetWindowLongPtrW(window, GWL_STYLE);
            let wanted = (WS_SYSMENU | WS_MAXIMIZEBOX | WS_MINIMIZEBOX) as isize;
            SetWindowLongPtrW(window, GWL_STYLE, style | wanted);
            SetWindowPos(
                window,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
            );
            SetWindowSubclass(window, Some(subclass), SUBCLASS_ID, 0) != 0
        }
    }

    /// The pointer at `lparam` (screen coordinates) in client pixels.
    fn client_point(hwnd: HWND, lparam: LPARAM) -> (f32, f32) {
        let mut p = POINT {
            x: (lparam & 0xFFFF) as i16 as i32,
            y: ((lparam >> 16) & 0xFFFF) as i16 as i32,
        };
        // SAFETY: a valid window and point.
        unsafe { ScreenToClient(hwnd, &mut p) };
        (p.x as f32, p.y as f32)
    }

    fn toggle_maximize(hwnd: HWND) {
        // SAFETY: our own window.
        unsafe {
            let zoomed = IsZoomed(hwnd) != 0;
            ShowWindow(hwnd, if zoomed { SW_RESTORE } else { SW_MAXIMIZE });
        }
    }

    unsafe extern "system" fn subclass(
        hwnd: HWND,
        msg: u32,
        w: WPARAM,
        l: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        let on_max = || w as u32 == HTMAXBUTTON;
        match msg {
            WM_NCHITTEST => {
                let (x, y) = client_point(hwnd, l);
                if on_button(x, y, max_button()) {
                    return HTMAXBUTTON as LRESULT;
                }
            }
            WM_NCMOUSEMOVE if on_max() => {
                let mut track = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE | TME_NONCLIENT,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                // SAFETY: a filled TRACKMOUSEEVENT for our window.
                unsafe { TrackMouseEvent(&mut track) };
                set_hovered(true);
                return 0;
            }
            WM_NCMOUSEMOVE | WM_NCMOUSELEAVE | WM_MOUSEMOVE => {
                set_hovered(false);
                PRESSED.store(false, Ordering::Relaxed);
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if on_max() => {
                PRESSED.store(true, Ordering::Relaxed);
                return 0;
            }
            WM_NCLBUTTONUP if on_max() => {
                if PRESSED.swap(false, Ordering::Relaxed) {
                    toggle_maximize(hwnd);
                }
                return 0;
            }
            WM_SYSKEYDOWN if w == VK_SPACE => {
                show_menu(hwnd, false);
                return 0;
            }
            WM_SYSCHAR if w == VK_SPACE => return 0,
            _ => {}
        }
        // SAFETY: everything else goes on to winit's procedure.
        unsafe { DefSubclassProc(hwnd, msg, w, l) }
    }

    pub fn show_system_menu(at_pointer: bool) {
        let hwnd = HWND_VALUE.load(Ordering::Relaxed);
        if hwnd != 0 {
            show_menu(hwnd as HWND, at_pointer);
        }
    }

    fn show_menu(hwnd: HWND, at_pointer: bool) {
        // SAFETY: our own window, on its thread; the menu is the window's
        // system menu, which Windows owns.
        unsafe {
            let menu = GetSystemMenu(hwnd, 0);
            if menu.is_null() {
                return;
            }
            let zoomed = IsZoomed(hwnd) != 0;
            let state = |on: bool| MF_BYCOMMAND | if on { MF_ENABLED } else { MF_GRAYED };
            EnableMenuItem(menu, SC_RESTORE, state(zoomed));
            EnableMenuItem(menu, SC_MOVE, state(!zoomed));
            EnableMenuItem(menu, SC_SIZE, state(!zoomed));
            EnableMenuItem(menu, SC_MAXIMIZE, state(!zoomed));
            let mut at = POINT::default();
            if at_pointer {
                GetCursorPos(&mut at);
            } else {
                let mut r = RECT::default();
                GetWindowRect(hwnd, &mut r);
                at = POINT {
                    x: r.left + 8,
                    y: r.top + 8,
                };
            }
            let cmd = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                at.x,
                at.y,
                0,
                hwnd,
                std::ptr::null(),
            );
            if cmd != 0 {
                PostMessageW(hwnd, WM_SYSCOMMAND, cmd as WPARAM, 0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_testing_the_maximize_button() {
        let rect = [100.0, 10.0, 136.0, 40.0];
        assert!(on_button(100.0, 10.0, rect));
        assert!(on_button(135.9, 39.9, rect));
        assert!(!on_button(136.0, 20.0, rect));
        assert!(!on_button(99.0, 20.0, rect));
        // No button (all zero) never matches.
        assert!(!on_button(0.0, 0.0, [0.0; 4]));
    }

    #[test]
    fn the_button_is_stored_in_pixels() {
        set_max_button(Some([10.0, 5.0, 46.0, 35.0]), 1.5);
        assert_eq!(max_button(), [15.0, 7.5, 69.0, 52.5]);
        set_max_button(None, 2.0);
        assert_eq!(max_button(), [0.0; 4]);
    }
}
