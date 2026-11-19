//! The installed copy and its installer: where Inno Setup put Reshot, in which mode, and
//! running a downloaded installer while its file is held against replacement.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use sha2::{Digest, Sha256};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
use windows::Win32::UI::Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, w};

/// Inno Setup's uninstall entry: the installer's AppId (`build/installer.iss`) plus `_is1`.
const UNINSTALL_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{8B4C4E31-2C4F-4E2E-9C1A-6E0B2E9A7D10}_is1");
const FILE_SHARE_READ: u32 = 0x1;

/// Where the installer put the running copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installation {
    pub dir: PathBuf,
    /// Installed for all users (Program Files, the uninstall entry in HKLM).
    pub all_users: bool,
}

/// The installation this executable belongs to, or None for a portable or developer copy,
/// which the installer must not overwrite.
pub fn current() -> Option<Installation> {
    let exe = std::env::current_exe().ok()?;
    let here = std::fs::canonicalize(exe.parent()?).ok()?;
    [(HKEY_CURRENT_USER, false), (HKEY_LOCAL_MACHINE, true)].into_iter().find_map(|(root, all_users)| {
        let dir = std::fs::canonicalize(install_location(root)?).ok()?;
        same_dir(&dir, &here).then_some(Installation { dir, all_users })
    })
}

fn same_dir(a: &Path, b: &Path) -> bool {
    a.as_os_str().to_string_lossy().to_lowercase() == b.as_os_str().to_string_lossy().to_lowercase()
}

fn install_location(root: HKEY) -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: buf is a live buffer of `size` bytes; RegGetValueW null-terminates REG_SZ.
    let status = unsafe {
        RegGetValueW(root, UNINSTALL_KEY, w!("InstallLocation"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut size))
    };
    if status.is_err() {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..len]);
    let s = s.trim().trim_end_matches('\\');
    (!s.is_empty()).then(|| PathBuf::from(s))
}

/// A downloaded installer, opened so that nobody can write, rename or delete it while it is
/// held: the hash checked is the file that runs.
pub struct HeldFile {
    path: PathBuf,
    file: File,
}

impl HeldFile {
    /// Opens `path` sharing read access only, and checks its SHA-256.
    pub fn verify(path: &Path, sha256: &[u8; 32]) -> Result<Self> {
        let mut file = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(path)?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        if hasher.finalize().as_slice() != sha256 {
            bail!("the downloaded installer does not match the release's checksum");
        }
        file.seek(SeekFrom::Start(0))?;
        Ok(Self { path: path.to_path_buf(), file })
    }

    /// Starts the installer with `arguments` and waits for it to end, returning its exit
    /// code. The file stays held until then.
    pub fn run_and_wait(self, arguments: &str) -> Result<u32> {
        let file = HSTRING::from(self.path.as_os_str());
        let params = HSTRING::from(arguments);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpVerb: w!("open"),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        // SAFETY: info points at live strings for the call; the process handle it returns is
        // waited on and closed here, once.
        unsafe {
            ShellExecuteExW(&mut info)?;
            let process: HANDLE = info.hProcess;
            if process.is_invalid() {
                bail!("the installer did not start");
            }
            let waited = WaitForSingleObject(process, INFINITE);
            let mut code = 1u32;
            let _ = GetExitCodeProcess(process, &mut code);
            let _ = CloseHandle(process);
            if waited != WAIT_OBJECT_0 {
                bail!("waiting for the installer failed");
            }
            drop(self.file);
            Ok(code)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn a_held_file_matches_its_hash_and_cannot_be_replaced() {
        let dir = std::env::temp_dir().join(format!("reshot-held-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("setup.exe");
        std::fs::File::create(&path).unwrap().write_all(b"installer").unwrap();
        let good: [u8; 32] = Sha256::digest(b"installer").into();

        assert!(HeldFile::verify(&path, &[0u8; 32]).is_err());
        let held = HeldFile::verify(&path, &good).unwrap();
        assert!(std::fs::OpenOptions::new().write(true).open(&path).is_err(), "writing is refused while held");
        assert!(std::fs::remove_file(&path).is_err(), "deleting is refused while held");
        assert!(std::fs::rename(&path, dir.join("other.exe")).is_err(), "renaming is refused while held");
        drop(held);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_developer_build_is_not_an_installation() {
        // target/debug is never where the installer put Reshot.
        assert_eq!(current(), None);
    }
}
