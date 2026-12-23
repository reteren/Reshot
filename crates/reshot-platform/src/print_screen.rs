//! Whether Windows keeps the bare Print Screen key for its own Snipping Tool.
//!
//! With "Use the Print screen key to open screen capture" on, `RegisterHotKey` for a bare
//! Print Screen still succeeds, but every press goes to the Snipping Tool and `WM_HOTKEY`
//! never arrives. Nothing fails, so the only way to know is to read the setting. Measured on
//! Windows 11 26H2: the value absent behaves as on, setting it to 0 hands the key back at
//! once without a sign-out, and Ctrl+PrtScn is not affected.

use anyhow::{Result, anyhow};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_DWORD, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
    RegSetKeyValueW,
};
use windows::core::w;

/// First build of Windows 11. Windows 10 never turned the snipping shortcut on by itself.
const WINDOWS_11_BUILD: u32 = 22000;

/// True when a bare Print Screen press goes to the Snipping Tool instead of to hotkeys.
pub fn taken_by_snipping() -> bool {
    snipping_owns_key(snipping_setting(), windows_build())
}

/// Turns the Windows shortcut off for the current user, which gives the key back to
/// ordinary hotkeys immediately. Only with the user's consent: it is a Windows setting.
pub fn release_from_snipping() -> Result<()> {
    let value: u32 = 0;
    // SAFETY: the data pointer and size describe a live u32.
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            w!("Control Panel\\Keyboard"),
            w!("PrintScreenKeyForSnippingEnabled"),
            REG_DWORD.0,
            Some((&value as *const u32).cast()),
            size_of::<u32>() as u32,
        )
    }
    .ok()
    .map_err(|e| anyhow!("could not turn off the Windows Print Screen shortcut: {e}"))
}

/// The decision, kept apart from the registry so it can be tested: an explicit value wins,
/// an absent one means on from Windows 11.
fn snipping_owns_key(setting: Option<u32>, build: u32) -> bool {
    match setting {
        Some(value) => value != 0,
        None => build >= WINDOWS_11_BUILD,
    }
}

fn snipping_setting() -> Option<u32> {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: value is a live u32 of `size` bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Control Panel\\Keyboard"),
            w!("PrintScreenKeyForSnippingEnabled"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
    };
    status.is_ok().then_some(value)
}

fn windows_build() -> u32 {
    let mut buf = [0u16; 32];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: buf is a live buffer of `size` bytes; RegGetValueW null-terminates REG_SZ.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
            w!("CurrentBuildNumber"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if status.is_err() {
        return 0;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len]).trim().parse().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_explicit_setting_wins() {
        assert!(snipping_owns_key(Some(1), 19045));
        assert!(!snipping_owns_key(Some(0), 26200));
    }

    #[test]
    fn an_absent_setting_is_on_from_windows_11() {
        assert!(snipping_owns_key(None, 22000));
        assert!(snipping_owns_key(None, 26200));
        assert!(!snipping_owns_key(None, 19045));
    }

    #[test]
    fn the_live_registry_can_be_read() {
        // Whatever the machine says, reading it must not fail into a nonsense build number.
        assert!(windows_build() >= 10240);
        let _ = taken_by_snipping();
    }
}
