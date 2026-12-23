//! Keeps the system cursor frozen at one pixel while the hidden capture overlay is open, so
//! screen shares and recordings never see the pointer move.
//!
//! `ClipCursor` confines the OS cursor to a 1x1 pixel rectangle at its entry point while
//! `WM_INPUT` (`RAWMOUSE`) keeps delivering relative motion deltas even when the freeze point
//! sits on a screen edge. The subclass rewrites mouse message coordinates in place for gpui,
//! keeps the frozen system cursor on `IDC_ARROW`, and shares the virtual position so the
//! overlay can draw a cursor visible only on the physical monitor.
//!
//! The clip is not ours alone: Windows drops it when the foreground changes, and a game or a
//! browser losing the focus clears it for everyone, sometimes after we have set it. Raw input
//! keeps coming all the same, so the virtual and the real cursor would move together. Every
//! mouse message therefore checks that the lock still holds and puts it back if it does not.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, MOUSE_MOVE_ABSOLUTE, MOUSE_VIRTUAL_DESKTOP, RAWINPUT, RAWINPUTDEVICE,
    RAWINPUTHEADER, RID_INPUT, RIDEV_INPUTSINK, RIDEV_REMOVE, RIM_TYPEMOUSE, RegisterRawInputDevices,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    ClipCursor, GetClipCursor, GetForegroundWindow, IDC_ARROW, IsWindowVisible, LoadCursorW, SPI_GETMOUSESPEED,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SendMessageW, SetCursor, SetCursorPos, SystemParametersInfoW, WA_INACTIVE, WM_ACTIVATE, WM_APP,
    WM_ENABLE, WM_INPUT, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN,
    WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SETCURSOR, WM_SHOWWINDOW, WM_XBUTTONDBLCLK, WM_XBUTTONDOWN, WM_XBUTTONUP,
};

use crate::win::{self, PxRect};

const SUBCLASS_ID: usize = 0x5245_5348;
/// Asks the subclass to freeze the cursor now, whatever happened before ([`engage`]).
const WM_ENGAGE: u32 = WM_APP + 0x52;
const HID_USAGE_PAGE_GENERIC: u16 = 0x01;
const HID_USAGE_GENERIC_MOUSE: u16 = 0x02;
// Win32 MK_LBUTTON | MK_RBUTTON | MK_MBUTTON | MK_XBUTTON1 | MK_XBUTTON2.
const BUTTON_MASK: u32 = 0x0001 | 0x0002 | 0x0010 | 0x0020 | 0x0040;

/// Live virtual cursor state shared between the Win32 subclass and the overlay view.
pub struct VirtualCursor {
    x: AtomicI32,
    y: AtomicI32,
    anchor_x: AtomicI32,
    anchor_y: AtomicI32,
    active: AtomicBool,
    /// Whether losing the lock has been logged for this overlay already.
    slipped: AtomicBool,
}

impl VirtualCursor {
    fn new(ax: i32, ay: i32) -> Self {
        Self {
            x: AtomicI32::new(ax),
            y: AtomicI32::new(ay),
            anchor_x: AtomicI32::new(ax),
            anchor_y: AtomicI32::new(ay),
            active: AtomicBool::new(true),
            slipped: AtomicBool::new(false),
        }
    }

    /// Current virtual cursor position in physical virtual-desktop screen pixels.
    pub fn position(&self) -> (i32, i32) {
        (self.x.load(Ordering::Acquire), self.y.load(Ordering::Acquire))
    }

    /// True while the system cursor is frozen and the overlay should draw the virtual cursor.
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    fn set_pos(&self, x: i32, y: i32) {
        self.x.store(x, Ordering::Release);
        self.y.store(y, Ordering::Release);
    }

    fn anchor(&self) -> (i32, i32) {
        (self.anchor_x.load(Ordering::Acquire), self.anchor_y.load(Ordering::Acquire))
    }

    fn set_anchor(&self, x: i32, y: i32) {
        self.anchor_x.store(x, Ordering::Release);
        self.anchor_y.store(y, Ordering::Release);
    }

    /// Puts the lock back if something took it away, while the freeze is on.
    fn hold(&self) {
        if !self.is_active() {
            return;
        }
        let anchor = self.anchor();
        let mut clip = RECT::default();
        // SAFETY: `clip` is a valid out-parameter.
        let clip = unsafe { GetClipCursor(&mut clip) }.is_ok().then_some(clip);
        if clip == Some(lock_rect(anchor)) && win::cursor_pos() == anchor {
            return;
        }
        lock_clip(anchor);
        if !self.slipped.swap(true, Ordering::AcqRel) {
            log::info!("Cursor freeze: the lock was taken away and is back on.");
        }
    }

    /// Releases the system cursor lock and leaves the OS cursor at the exact freeze anchor.
    /// Idempotent: a second call after release never moves the cursor again.
    pub fn release(&self) {
        if self.active.swap(false, Ordering::AcqRel) {
            let (ax, ay) = self.anchor();
            // SAFETY: restoring the OS cursor to its frozen anchor and clearing ClipCursor.
            unsafe {
                let _ = SetCursorPos(ax, ay);
                let _ = ClipCursor(None);
            }
        }
    }
}

struct FreezeState {
    bounds: PxRect,
    vx: f32,
    vy: f32,
    last_px: (i32, i32),
    speed: f32,
    last_abs: Option<(i32, i32)>,
    buttons: u32,
    shared: Arc<VirtualCursor>,
}

impl FreezeState {
    fn new(bounds: PxRect, anchor: (i32, i32), speed: f32) -> Self {
        let anchor = clamp_point(anchor, bounds);
        let shared = Arc::new(VirtualCursor::new(anchor.0, anchor.1));
        Self {
            bounds,
            vx: anchor.0 as f32,
            vy: anchor.1 as f32,
            last_px: anchor,
            speed,
            last_abs: None,
            buttons: 0,
            shared,
        }
    }

    fn apply_relative(&mut self, dx: i32, dy: i32) -> Option<(i32, i32)> {
        if dx == 0 && dy == 0 {
            return None;
        }
        let (nx, ny) = step_virtual(self.vx, self.vy, dx as f32 * self.speed, dy as f32 * self.speed, self.bounds);
        self.vx = nx;
        self.vy = ny;
        self.commit_pos()
    }

    fn apply_absolute(&mut self, ax: i32, ay: i32, area: PxRect) -> Option<(i32, i32)> {
        let mapped = map_absolute(ax, ay, area);
        let prev = self.last_abs.replace(mapped)?;
        let dx = mapped.0 - prev.0;
        let dy = mapped.1 - prev.1;
        if dx == 0 && dy == 0 {
            return None;
        }
        let (nx, ny) = step_virtual(self.vx, self.vy, dx as f32, dy as f32, self.bounds);
        self.vx = nx;
        self.vy = ny;
        self.commit_pos()
    }

    fn commit_pos(&mut self) -> Option<(i32, i32)> {
        let px = clamp_point((self.vx.round() as i32, self.vy.round() as i32), self.bounds);
        if px == self.last_px {
            return None;
        }
        self.last_px = px;
        self.shared.set_pos(px.0, px.1);
        Some(px)
    }

    fn unlock(&mut self) {
        self.buttons = 0;
        self.last_abs = None;
        self.shared.release();
    }

    fn relock(&mut self) {
        if self.shared.is_active() {
            self.shared.hold();
            return;
        }
        let anchor = clamp_point(win::cursor_pos(), self.bounds);
        self.shared.set_anchor(anchor.0, anchor.1);
        self.vx = anchor.0 as f32;
        self.vy = anchor.1 as f32;
        self.last_px = anchor;
        self.last_abs = None;
        self.buttons = 0;
        self.shared.set_pos(anchor.0, anchor.1);
        self.shared.active.store(true, Ordering::Release);
        lock_clip(anchor);
    }
}

/// Installs the cursor-freeze subclass and raw mouse input on `hwnd`, confining the OS cursor to
/// its current pixel inside `bounds`. Returns `None` if raw input or subclassing could not be
/// registered (the caller should fall back to [`win::use_arrow_cursor`]).
pub fn install(hwnd: HWND, bounds: PxRect) -> Option<Arc<VirtualCursor>> {
    if bounds.width() <= 0 || bounds.height() <= 0 {
        return None;
    }
    let anchor = clamp_point(win::cursor_pos(), bounds);
    let speed = windows_pointer_speed();
    let state = Box::new(FreezeState::new(bounds, anchor, speed));
    let shared = Arc::clone(&state.shared);
    let ptr = Box::into_raw(state);

    // SAFETY: subclassing our own window on its thread; ownership of `ptr` moves to `proc` and
    // is reclaimed in `WM_NCDESTROY` (or immediately below on setup failure).
    unsafe {
        if !SetWindowSubclass(hwnd, Some(proc), SUBCLASS_ID, ptr as usize).as_bool() {
            drop(Box::from_raw(ptr));
            return None;
        }
        let device = RAWINPUTDEVICE {
            usUsagePage: HID_USAGE_PAGE_GENERIC,
            usUsage: HID_USAGE_GENERIC_MOUSE,
            // Also while another window has the foreground: over a stubborn game the overlay may be
            // up and frozen before it is the foreground window, and the pointer must not be stuck.
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        };
        if let Err(e) = RegisterRawInputDevices(&[device], std::mem::size_of::<RAWINPUTDEVICE>() as u32) {
            log::warn!("Cursor freeze: RegisterRawInputDevices failed: {e}");
            let _ = RemoveWindowSubclass(hwnd, Some(proc), SUBCLASS_ID);
            drop(Box::from_raw(ptr));
            return None;
        }
        lock_clip(anchor);
        if let Ok(arrow) = LoadCursorW(None, IDC_ARROW) {
            SetCursor(Some(arrow));
        }
    }
    Some(shared)
}

/// Makes sure the cursor is frozen, once the overlay is up and has the foreground: the messages
/// of showing and activating a window come in no fixed order, and one of them may have let go.
pub fn engage(hwnd: HWND) {
    // SAFETY: a message to our own window; without the subclass it is ignored.
    unsafe {
        SendMessageW(hwnd, WM_ENGAGE, None, None);
    }
}

unsafe extern "system" fn proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    ref_data: usize,
) -> LRESULT {
    if ref_data == 0 {
        // SAFETY: forwarding unhandled subclass message.
        return unsafe { DefSubclassProc(hwnd, msg, wp, lp) };
    }
    let state_ptr = ref_data as *mut FreezeState;

    // SAFETY: `state_ptr` lives until `WM_NCDESTROY`. We never hold a `&mut FreezeState` across
    // any `DefSubclassProc` call so re-entrant messages (e.g. a click closing the window) cannot
    // alias or use freed memory.
    unsafe {
        match msg {
            WM_NCDESTROY => {
                let mut state = Box::from_raw(state_ptr);
                state.unlock();
                unregister_raw_mouse();
                let _ = RemoveWindowSubclass(hwnd, Some(proc), SUBCLASS_ID);
                drop(state);
                return DefSubclassProc(hwnd, msg, wp, lp);
            }
            WM_SETCURSOR => {
                if IsWindowEnabled(hwnd).as_bool() {
                    if let Ok(arrow) = LoadCursorW(None, IDC_ARROW) {
                        SetCursor(Some(arrow));
                    }
                    return LRESULT(1);
                }
            }
            WM_ACTIVATE => {
                let active = (wp.0 & 0xffff) as u32 != WA_INACTIVE;
                if !active || !IsWindowEnabled(hwnd).as_bool() {
                    (*state_ptr).unlock();
                } else if IsWindowVisible(hwnd).as_bool() {
                    (*state_ptr).relock();
                }
            }
            WM_ENGAGE => {
                if IsWindowVisible(hwnd).as_bool() && IsWindowEnabled(hwnd).as_bool() {
                    (*state_ptr).relock();
                }
                return LRESULT(0);
            }
            WM_ENABLE => {
                if wp.0 == 0 {
                    (*state_ptr).unlock();
                } else if IsWindowVisible(hwnd).as_bool() {
                    (*state_ptr).relock();
                }
            }
            WM_SHOWWINDOW => {
                if wp.0 == 0 {
                    (*state_ptr).unlock();
                } else if GetForegroundWindow() == hwnd && IsWindowEnabled(hwnd).as_bool() {
                    (*state_ptr).relock();
                }
            }
            WM_MOUSELEAVE => {
                if (*state_ptr).shared.is_active() {
                    return LRESULT(0);
                }
            }
            WM_INPUT => {
                let move_event = {
                    let state = &mut *state_ptr;
                    if state.shared.is_active() && IsWindowEnabled(hwnd).as_bool() {
                        state.shared.hold();
                        read_raw_mouse(lp).and_then(|mouse| {
                            let next = if (mouse.usFlags.0 & MOUSE_MOVE_ABSOLUTE.0) != 0 {
                                let area = if (mouse.usFlags.0 & MOUSE_VIRTUAL_DESKTOP.0) != 0 {
                                    state.bounds
                                } else {
                                    win::primary_monitor_bounds()
                                };
                                state.apply_absolute(mouse.lLastX, mouse.lLastY, area)
                            } else {
                                state.apply_relative(mouse.lLastX, mouse.lLastY)
                            };
                            next.map(|pt| (pt, state.buttons))
                        })
                    } else {
                        None
                    }
                };
                if let Some((screen_pt, buttons)) = move_event {
                    let client_lp = screen_to_client_lparam(hwnd, screen_pt);
                    let _ = DefSubclassProc(hwnd, WM_MOUSEMOVE, WPARAM(buttons as usize), client_lp);
                }
                return DefSubclassProc(hwnd, msg, wp, lp);
            }
            WM_MOUSEMOVE
            | WM_LBUTTONDOWN
            | WM_LBUTTONUP
            | WM_LBUTTONDBLCLK
            | WM_RBUTTONDOWN
            | WM_RBUTTONUP
            | WM_RBUTTONDBLCLK
            | WM_MBUTTONDOWN
            | WM_MBUTTONUP
            | WM_MBUTTONDBLCLK
            | WM_XBUTTONDOWN
            | WM_XBUTTONUP
            | WM_XBUTTONDBLCLK => {
                let rewritten = {
                    let state = &mut *state_ptr;
                    if state.shared.is_active() && IsWindowEnabled(hwnd).as_bool() {
                        state.shared.hold();
                        state.buttons = (wp.0 as u32) & BUTTON_MASK;
                        Some(state.last_px)
                    } else {
                        None
                    }
                };
                if let Some(screen_pt) = rewritten {
                    let client_lp = screen_to_client_lparam(hwnd, screen_pt);
                    return DefSubclassProc(hwnd, msg, wp, client_lp);
                }
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let rewritten = {
                    let state = &*state_ptr;
                    (state.shared.is_active() && IsWindowEnabled(hwnd).as_bool()).then_some(state.last_px)
                };
                if let Some(screen_pt) = rewritten {
                    return DefSubclassProc(hwnd, msg, wp, pack_point(screen_pt.0, screen_pt.1));
                }
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

unsafe fn read_raw_mouse(lp: LPARAM) -> Option<windows::Win32::UI::Input::RAWMOUSE> {
    let mut raw = RAWINPUT::default();
    let mut size = std::mem::size_of::<RAWINPUT>() as u32;
    let header_size = std::mem::size_of::<RAWINPUTHEADER>() as u32;
    let read = unsafe {
        GetRawInputData(
            HRAWINPUT(lp.0 as _),
            RID_INPUT,
            Some(&mut raw as *mut RAWINPUT as *mut core::ffi::c_void),
            &mut size,
            header_size,
        )
    };
    if read == u32::MAX || raw.header.dwType != RIM_TYPEMOUSE.0 {
        return None;
    }
    Some(unsafe { raw.data.mouse })
}

unsafe fn unregister_raw_mouse() {
    let remove = RAWINPUTDEVICE {
        usUsagePage: HID_USAGE_PAGE_GENERIC,
        usUsage: HID_USAGE_GENERIC_MOUSE,
        dwFlags: RIDEV_REMOVE,
        hwndTarget: HWND::default(),
    };
    let _ = unsafe { RegisterRawInputDevices(&[remove], std::mem::size_of::<RAWINPUTDEVICE>() as u32) };
}

fn lock_rect(anchor: (i32, i32)) -> RECT {
    RECT { left: anchor.0, top: anchor.1, right: anchor.0 + 1, bottom: anchor.1 + 1 }
}

fn lock_clip(anchor: (i32, i32)) {
    let rect = lock_rect(anchor);
    // SAFETY: plain Win32 cursor confinement to the single freeze pixel.
    unsafe {
        let _ = SetCursorPos(anchor.0, anchor.1);
        let _ = ClipCursor(Some(&rect));
    }
}

fn screen_to_client_lparam(hwnd: HWND, screen_pt: (i32, i32)) -> LPARAM {
    let mut pt = POINT { x: screen_pt.0, y: screen_pt.1 };
    // SAFETY: valid HWND and POINT.
    unsafe {
        let _ = ScreenToClient(hwnd, &mut pt);
    }
    pack_point(pt.x, pt.y)
}

fn pack_point(x: i32, y: i32) -> LPARAM {
    let lo = (x.clamp(i16::MIN as i32, i16::MAX as i32) as i16) as u16 as u32;
    let hi = (y.clamp(i16::MIN as i32, i16::MAX as i32) as i16) as u16 as u32;
    LPARAM((lo | (hi << 16)) as usize as isize)
}

fn clamp_point(p: (i32, i32), b: PxRect) -> (i32, i32) {
    let max_x = (b.right - 1).max(b.left);
    let max_y = (b.bottom - 1).max(b.top);
    (p.0.clamp(b.left, max_x), p.1.clamp(b.top, max_y))
}

fn step_virtual(vx: f32, vy: f32, dx: f32, dy: f32, b: PxRect) -> (f32, f32) {
    let max_x = (b.right - 1).max(b.left) as f32;
    let max_y = (b.bottom - 1).max(b.top) as f32;
    ((vx + dx).clamp(b.left as f32, max_x), (vy + dy).clamp(b.top as f32, max_y))
}

fn map_absolute(ax: i32, ay: i32, area: PxRect) -> (i32, i32) {
    let w = area.width().max(1) as i64;
    let h = area.height().max(1) as i64;
    let x = area.left as i64 + (ax.clamp(0, 65535) as i64 * (w - 1)) / 65535;
    let y = area.top as i64 + (ay.clamp(0, 65535) as i64 * (h - 1)) / 65535;
    (x as i32, y as i32)
}

/// Windows pointer-speed scale for `SPI_GETMOUSESPEED` (1..=20, default 10 = 1.0x).
fn pointer_speed_multiplier(setting: u32) -> f32 {
    const TABLE: [f32; 20] = [
        1.0 / 32.0, 1.0 / 16.0, 1.0 / 8.0, 2.0 / 8.0, 3.0 / 8.0,
        4.0 / 8.0,  5.0 / 8.0,  6.0 / 8.0, 7.0 / 8.0, 1.0,
        1.25, 1.5, 1.75, 2.0, 2.25, 2.5, 2.75, 3.0, 3.25, 3.5,
    ];
    let idx = setting.clamp(1, 20) as usize - 1;
    TABLE[idx]
}

fn windows_pointer_speed() -> f32 {
    let mut speed: u32 = 10;
    // SAFETY: `speed` is a valid u32 out-parameter for SPI_GETMOUSESPEED.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETMOUSESPEED,
            0,
            Some(&mut speed as *mut u32 as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
    };
    if ok { pointer_speed_multiplier(speed) } else { 1.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer_speed_matches_windows_table() {
        assert_eq!(pointer_speed_multiplier(10), 1.0);
        assert_eq!(pointer_speed_multiplier(6), 0.5);
        assert_eq!(pointer_speed_multiplier(14), 2.0);
        assert_eq!(pointer_speed_multiplier(0), 1.0 / 32.0);
        assert_eq!(pointer_speed_multiplier(99), 3.5);
    }

    #[test]
    fn relative_motion_works_when_frozen_on_screen_edge_and_clamps_virtual_bounds() {
        let bounds = PxRect { left: -1920, top: 0, right: 2560, bottom: 1440 };
        let mut s = FreezeState::new(bounds, (-1920, 0), 1.0);
        assert_eq!(s.shared.position(), (-1920, 0));

        // Moving away from the left/top edge works immediately; moving past it clamps cleanly.
        assert_eq!(s.apply_relative(500, 300), Some((-1420, 300)));
        assert_eq!(s.apply_relative(-100, -50), Some((-1520, 250)));
        assert_eq!(s.apply_relative(-9999, -9999), Some((-1920, 0)));
        assert_eq!(s.apply_relative(9999, 9999), Some((2559, 1439)));
    }

    #[test]
    fn fractional_speed_accumulates_without_losing_slow_moves() {
        let bounds = PxRect { left: 0, top: 0, right: 1920, bottom: 1080 };
        let mut s = FreezeState::new(bounds, (100, 100), 0.25);
        assert_eq!(s.apply_relative(1, 0), None);
        assert_eq!(s.apply_relative(1, 0), Some((101, 100)));
    }

    #[test]
    fn pack_point_preserves_negative_multi_monitor_coordinates() {
        let lp = pack_point(-500, -12);
        let x = (lp.0 & 0xffff) as i16 as i32;
        let y = ((lp.0 >> 16) & 0xffff) as i16 as i32;
        assert_eq!((x, y), (-500, -12));
    }

    #[test]
    fn absolute_input_computes_relative_delta_from_previous_sample() {
        let bounds = PxRect { left: 0, top: 0, right: 1000, bottom: 1000 };
        let mut s = FreezeState::new(bounds, (200, 200), 1.0);
        // First sample establishes baseline without jumping away from the anchor.
        assert_eq!(s.apply_absolute(0, 0, bounds), None);
        assert_eq!(s.shared.position(), (200, 200));
        // Half the screen right/down moves the virtual cursor by ~500 px.
        let moved = s.apply_absolute(32768, 32768, bounds).unwrap();
        assert!((moved.0 - 700).abs() <= 1);
        assert!((moved.1 - 700).abs() <= 1);
    }

    #[test]
    fn subclass_rewrites_mouse_coordinates_locks_arrow_and_releases_cleanly() {
        use std::sync::atomic::AtomicIsize;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursor, HTCLIENT, IDC_CROSS, RegisterClassW,
            SendMessageW, WINDOW_EX_STYLE, WNDCLASSW, WS_OVERLAPPED,
        };
        use windows::core::w;

        static LAST_LBUTTON_LP: AtomicIsize = AtomicIsize::new(0);
        static LAST_WHEEL_LP: AtomicIsize = AtomicIsize::new(0);

        unsafe extern "system" fn test_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            if msg == WM_LBUTTONDOWN {
                LAST_LBUTTON_LP.store(lp.0, Ordering::SeqCst);
                return LRESULT(0);
            }
            if msg == WM_MOUSEWHEEL {
                LAST_WHEEL_LP.store(lp.0, Ordering::SeqCst);
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }

        struct Guard(HWND);
        impl Drop for Guard {
            fn drop(&mut self) {
                unsafe {
                    let _ = DestroyWindow(self.0);
                    let _ = ClipCursor(None);
                }
            }
        }

        unsafe {
            let hinst = GetModuleHandleW(None).unwrap();
            let class = WNDCLASSW {
                lpfnWndProc: Some(test_wndproc),
                hInstance: hinst.into(),
                lpszClassName: w!("reshot.cursor_freeze.test"),
                ..Default::default()
            };
            let _ = RegisterClassW(&class);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("reshot.cursor_freeze.test"),
                w!("freeze-test"),
                WS_OVERLAPPED,
                0,
                0,
                200,
                200,
                None,
                None,
                Some(hinst.into()),
                None,
            )
            .unwrap();
            let _guard = Guard(hwnd);

            let bounds = PxRect { left: -1920, top: 0, right: 2560, bottom: 1440 };
            let vc = install(hwnd, bounds).expect("install cursor freeze");
            assert!(vc.is_active());

            // Arrow cursor lock works through the same subclass.
            let arrow = LoadCursorW(None, IDC_ARROW).unwrap();
            let cross = LoadCursorW(None, IDC_CROSS).unwrap();
            SetCursor(Some(cross));
            let sc_lp = LPARAM(((WM_MOUSEMOVE << 16) | (HTCLIENT & 0xffff)) as isize);
            assert_eq!(SendMessageW(hwnd, WM_SETCURSOR, Some(WPARAM(hwnd.0 as usize)), Some(sc_lp)).0, 1);
            assert_eq!(GetCursor(), arrow);

            // Another program clears the clip and the real cursor gets away: the next mouse
            // message brings it back, and the virtual one stays where it was.
            let anchor = vc.anchor();
            let _ = ClipCursor(None);
            if SetCursorPos(anchor.0 + 3, anchor.1).is_ok() {
                let _ = SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), Some(LPARAM(0)));
                let mut clip = RECT::default();
                GetClipCursor(&mut clip).unwrap();
                assert_eq!(clip, lock_rect(anchor));
                assert_eq!(win::cursor_pos(), anchor);
                assert_eq!(vc.position(), anchor);
            }

            // Click & wheel messages arriving with dummy coordinates get rewritten to the virtual pos.
            let pos = vc.position();
            let expected_client = screen_to_client_lparam(hwnd, pos);
            let dummy = pack_point(1, 2);
            let _ = SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(0x0001)), Some(dummy));
            assert_eq!(LAST_LBUTTON_LP.load(Ordering::SeqCst), expected_client.0);

            let _ = SendMessageW(hwnd, WM_MOUSEWHEEL, Some(WPARAM(120usize << 16)), Some(dummy));
            assert_eq!(LAST_WHEEL_LP.load(Ordering::SeqCst), pack_point(pos.0, pos.1).0);

            // Disabling the window (like opening Save As) immediately releases the freeze.
            let _ = EnableWindow(hwnd, false);
            assert!(!vc.is_active());
        }
    }
}
