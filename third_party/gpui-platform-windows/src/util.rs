use std::sync::OnceLock;

use gpui_util::ResultExt;
use windows::{
    UI::{
        Color,
        ViewManagement::{UIColorType, UISettings},
    },
    Win32::{
        Foundation::*, Graphics::Dwm::*, System::SystemInformation::OSVERSIONINFOW,
        UI::WindowsAndMessaging::*,
    },
    core::BOOL,
};

use crate::*;
use gpui::*;

pub(crate) trait HiLoWord {
    fn hiword(&self) -> u16;
    fn loword(&self) -> u16;
    fn signed_hiword(&self) -> i16;
    fn signed_loword(&self) -> i16;
}

impl HiLoWord for WPARAM {
    fn hiword(&self) -> u16 {
        ((self.0 >> 16) & 0xFFFF) as u16
    }

    fn loword(&self) -> u16 {
        (self.0 & 0xFFFF) as u16
    }

    fn signed_hiword(&self) -> i16 {
        ((self.0 >> 16) & 0xFFFF) as i16
    }

    fn signed_loword(&self) -> i16 {
        (self.0 & 0xFFFF) as i16
    }
}

impl HiLoWord for LPARAM {
    fn hiword(&self) -> u16 {
        ((self.0 >> 16) & 0xFFFF) as u16
    }

    fn loword(&self) -> u16 {
        (self.0 & 0xFFFF) as u16
    }

    fn signed_hiword(&self) -> i16 {
        ((self.0 >> 16) & 0xFFFF) as i16
    }

    fn signed_loword(&self) -> i16 {
        (self.0 & 0xFFFF) as i16
    }
}

pub(crate) unsafe fn get_window_long(hwnd: HWND, nindex: WINDOW_LONG_PTR_INDEX) -> isize {
    #[cfg(target_pointer_width = "64")]
    unsafe {
        GetWindowLongPtrW(hwnd, nindex)
    }
    #[cfg(target_pointer_width = "32")]
    unsafe {
        GetWindowLongW(hwnd, nindex) as isize
    }
}

pub(crate) unsafe fn set_window_long(
    hwnd: HWND,
    nindex: WINDOW_LONG_PTR_INDEX,
    dwnewlong: isize,
) -> isize {
    #[cfg(target_pointer_width = "64")]
    unsafe {
        SetWindowLongPtrW(hwnd, nindex, dwnewlong)
    }
    #[cfg(target_pointer_width = "32")]
    unsafe {
        SetWindowLongW(hwnd, nindex, dwnewlong as i32) as isize
    }
}

pub(crate) fn windows_credentials_target_name(url: &str) -> String {
    format!("zed:url={}", url)
}

/// Nemora (F32): Chromium's cursors of the middle button's autoscroll (`ui/resources/cursors`, its
/// licence beside them). Windows has none of its own.
const PANNING: [(CursorStyle, &[u8]); 11] = [
    (CursorStyle::MiddlePanning, include_bytes!("../resources/cursors/pan_middle.cur")),
    (CursorStyle::MiddlePanningVertical, include_bytes!("../resources/cursors/pan_middle_vertical.cur")),
    (CursorStyle::MiddlePanningHorizontal, include_bytes!("../resources/cursors/pan_middle_horizontal.cur")),
    (CursorStyle::PanNorth, include_bytes!("../resources/cursors/pan_north.cur")),
    (CursorStyle::PanNorthEast, include_bytes!("../resources/cursors/pan_north_east.cur")),
    (CursorStyle::PanEast, include_bytes!("../resources/cursors/pan_east.cur")),
    (CursorStyle::PanSouthEast, include_bytes!("../resources/cursors/pan_south_east.cur")),
    (CursorStyle::PanSouth, include_bytes!("../resources/cursors/pan_south.cur")),
    (CursorStyle::PanSouthWest, include_bytes!("../resources/cursors/pan_south_west.cur")),
    (CursorStyle::PanWest, include_bytes!("../resources/cursors/pan_west.cur")),
    (CursorStyle::PanNorthWest, include_bytes!("../resources/cursors/pan_north_west.cur")),
];

/// The cursor of the first image of a `.cur` file, at the system's cursor size, as `LoadCursor`
/// gives Chromium its own.
fn cursor_from_file(file: &[u8]) -> Option<HCURSOR> {
    // After the 6 bytes of the directory, its first entry: the hotspot at 10 and 12, the image's
    // length at 14 and where it is at 18.
    let word = |at: usize| u16::from_le_bytes([file[at], file[at + 1]]);
    let long = |at: usize| u32::from_le_bytes([file[at], file[at + 1], file[at + 2], file[at + 3]]) as usize;
    let (length, at) = (long(14), long(18));
    // A cursor's resource is its hotspot, then the image.
    let mut resource = Vec::with_capacity(4 + length);
    resource.extend_from_slice(&word(10).to_le_bytes());
    resource.extend_from_slice(&word(12).to_le_bytes());
    resource.extend_from_slice(file.get(at..at + length)?);
    let icon = unsafe { CreateIconFromResourceEx(&resource, false, 0x0003_0000, 0, 0, LR_DEFAULTSIZE) }.log_err()?;
    Some(HCURSOR(icon.0))
}

pub(crate) fn load_cursor(style: CursorStyle) -> Option<HCURSOR> {
    static PANNED: [OnceLock<SafeCursor>; 11] = [const { OnceLock::new() }; 11];
    if let Some(at) = PANNING.iter().position(|(panning, _)| *panning == style) {
        let cursor = PANNED[at].get_or_init(|| cursor_from_file(PANNING[at].1).unwrap_or_default().into());
        if !cursor.is_invalid() {
            return Some(**cursor);
        }
    }
    static ARROW: OnceLock<SafeCursor> = OnceLock::new();
    static IBEAM: OnceLock<SafeCursor> = OnceLock::new();
    static CROSS: OnceLock<SafeCursor> = OnceLock::new();
    static HAND: OnceLock<SafeCursor> = OnceLock::new();
    static SIZEWE: OnceLock<SafeCursor> = OnceLock::new();
    static SIZENS: OnceLock<SafeCursor> = OnceLock::new();
    static SIZENWSE: OnceLock<SafeCursor> = OnceLock::new();
    static SIZENESW: OnceLock<SafeCursor> = OnceLock::new();
    static NO: OnceLock<SafeCursor> = OnceLock::new();
    static SIZEALL: OnceLock<SafeCursor> = OnceLock::new();
    let (lock, name) = match style {
        CursorStyle::IBeam | CursorStyle::IBeamCursorForVerticalLayout => (&IBEAM, IDC_IBEAM),
        CursorStyle::Crosshair => (&CROSS, IDC_CROSS),
        CursorStyle::PointingHand | CursorStyle::DragLink => (&HAND, IDC_HAND),
        CursorStyle::ResizeLeft
        | CursorStyle::ResizeRight
        | CursorStyle::ResizeLeftRight
        | CursorStyle::ResizeColumn => (&SIZEWE, IDC_SIZEWE),
        CursorStyle::ResizeUp
        | CursorStyle::ResizeDown
        | CursorStyle::ResizeUpDown
        | CursorStyle::ResizeRow => (&SIZENS, IDC_SIZENS),
        CursorStyle::ResizeUpLeftDownRight => (&SIZENWSE, IDC_SIZENWSE),
        CursorStyle::ResizeUpRightDownLeft => (&SIZENESW, IDC_SIZENESW),
        CursorStyle::OperationNotAllowed => (&NO, IDC_NO),
        // Reshot (RESHOT.md, R2): Windows has no hands; what can be moved shows its move cursor.
        CursorStyle::OpenHand | CursorStyle::ClosedHand => (&SIZEALL, IDC_SIZEALL),
        _ => (&ARROW, IDC_ARROW),
    };
    Some(
        *(*lock.get_or_init(|| {
            HCURSOR(
                unsafe { LoadImageW(None, name, IMAGE_CURSOR, 0, 0, LR_DEFAULTSIZE | LR_SHARED) }
                    .log_err()
                    .unwrap_or_default()
                    .0,
            )
            .into()
        })),
    )
}

/// This function is used to configure the dark mode for the window built-in title bar.
pub(crate) fn configure_dwm_dark_mode(hwnd: HWND, appearance: WindowAppearance) {
    let dark_mode_enabled: BOOL = match appearance {
        WindowAppearance::Dark | WindowAppearance::VibrantDark => true.into(),
        WindowAppearance::Light | WindowAppearance::VibrantLight => false.into(),
    };
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_mode_enabled as *const _ as _,
            std::mem::size_of::<BOOL>() as u32,
        )
        .log_err();
    }
}

#[inline]
pub(crate) fn logical_point(x: f32, y: f32, scale_factor: f32) -> Point<Pixels> {
    Point {
        x: px(x / scale_factor),
        y: px(y / scale_factor),
    }
}

// https://learn.microsoft.com/en-us/windows/apps/desktop/modernize/apply-windows-themes
#[inline]
pub(crate) fn system_appearance() -> Result<WindowAppearance> {
    let ui_settings = UISettings::new()?;
    let foreground_color = ui_settings.GetColorValue(UIColorType::Foreground)?;
    // If the foreground is light, then is_color_light will evaluate to true,
    // meaning Dark mode is enabled.
    if is_color_light(&foreground_color) {
        Ok(WindowAppearance::Dark)
    } else {
        Ok(WindowAppearance::Light)
    }
}

#[inline(always)]
fn is_color_light(color: &Color) -> bool {
    ((5 * color.G as u32) + (2 * color.R as u32) + color.B as u32) > (8 * 128)
}

/// Returns the build number of the running Windows OS, or 0 if it can't be determined.
pub(crate) fn windows_build_number() -> u32 {
    let mut version = OSVERSIONINFOW {
        dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // `RtlGetVersion` is used over `GetVersionEx`, which lies about the version for
    // applications that aren't manifested for it.
    let status = unsafe { windows::Wdk::System::SystemServices::RtlGetVersion(&mut version) };
    if let Err(error) = status.ok() {
        log::error!("Failed to query the Windows version: {error}");
        return 0;
    }
    version.dwBuildNumber
}

#[cfg(test)]
mod tests {
    use windows::Win32::{
        Graphics::Gdi::DeleteObject,
        UI::WindowsAndMessaging::{
            DestroyCursor, GetIconInfo, GetSystemMetrics, HICON, ICONINFO, SM_CXCURSOR, SM_CYCURSOR,
        },
    };

    use super::{PANNING, cursor_from_file};

    /// Nemora (F32): every cursor of the middle button's autoscroll is made, at the system's cursor
    /// size, with its hotspot in the middle as Chromium's files have it.
    #[test]
    fn the_cursors_of_the_middle_button_are_made() {
        let (width, height) = unsafe { (GetSystemMetrics(SM_CXCURSOR), GetSystemMetrics(SM_CYCURSOR)) };
        for (style, file) in PANNING {
            let cursor = cursor_from_file(file).unwrap_or_else(|| panic!("{style:?} is not made"));
            let mut info = ICONINFO::default();
            unsafe { GetIconInfo(HICON(cursor.0), &mut info) }.expect("its info");
            assert!(!info.fIcon.as_bool(), "{style:?} is a cursor");
            assert_eq!((info.xHotspot as i32, info.yHotspot as i32), (width / 2, height / 2), "{style:?}");
            unsafe {
                let _ = DeleteObject(info.hbmMask.into());
                let _ = DeleteObject(info.hbmColor.into());
                let _ = DestroyCursor(cursor);
            }
        }
    }
}
