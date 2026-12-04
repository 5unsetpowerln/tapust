//! The registry and the shell's known folders.

use std::path::PathBuf;

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW,
    RegDeleteTreeW, RegSetValueExW,
};
use windows::Win32::UI::Shell::{KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows::core::{GUID, HSTRING};

/// The user's uninstall entries, where Settings' Apps lists what to remove.
pub const UNINSTALL: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";

fn checked(status: WIN32_ERROR, what: &str) -> Result<(), String> {
    match status {
        ERROR_SUCCESS => Ok(()),
        _ => Err(format!("{what}: {}", std::io::Error::from_raw_os_error(status.0 as i32))),
    }
}

/// An open registry key, closed when dropped.
pub struct Key(HKEY);

impl Key {
    pub fn create(path: &str) -> Result<Key, String> {
        let mut key = HKEY::default();
        // SAFETY: an out pointer to a key handle.
        let status = unsafe {
            RegCreateKeyExW(HKEY_CURRENT_USER, &HSTRING::from(path), None, None, REG_OPTION_NON_VOLATILE, KEY_WRITE, None, &mut key, None)
        };
        checked(status, &format!(r"cannot create HKCU\{path}"))?;
        Ok(Key(key))
    }

    pub fn set_string(&self, name: &str, value: &str) -> Result<(), String> {
        let data: Vec<u8> = value.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
        // SAFETY: an open key and a NUL-terminated UTF-16 string as bytes.
        checked(unsafe { RegSetValueExW(self.0, &HSTRING::from(name), None, REG_SZ, Some(&data)) }, &format!("cannot set {name}"))
    }

    pub fn set_dword(&self, name: &str, value: u32) -> Result<(), String> {
        // SAFETY: an open key and four bytes.
        checked(
            unsafe { RegSetValueExW(self.0, &HSTRING::from(name), None, REG_DWORD, Some(&value.to_le_bytes())) },
            &format!("cannot set {name}"),
        )
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: a key this value opened.
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

/// Removes HKCU\`path` and everything under it; a key that is not there is fine.
pub fn delete_tree(path: &str) -> Result<(), String> {
    // SAFETY: plain call.
    match unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(path)) } {
        ERROR_FILE_NOT_FOUND => Ok(()),
        status => checked(status, &format!(r"cannot remove HKCU\{path}")),
    }
}

/// A known folder's path, such as FOLDERID_Programs.
pub fn known_folder(id: &GUID) -> Result<PathBuf, String> {
    // SAFETY: the returned string is freed below.
    let path = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) }.map_err(|err| err.message())?;
    // SAFETY: a NUL-terminated string from the shell.
    let owned = unsafe { path.to_string() }.map_err(|err| err.to_string());
    // SAFETY: SHGetKnownFolderPath allocated it with the task allocator.
    unsafe { CoTaskMemFree(Some(path.0.cast())) };
    owned.map(PathBuf::from)
}
