//! The registry and the shell's known folders.

use std::path::PathBuf;

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE,
    RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegEnumKeyExW, RegEnumValueW,
    RegGetValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows::Win32::UI::Shell::{KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows::core::{GUID, HSTRING, PWSTR};

/// The user's uninstall entries, where Settings' Apps lists what to remove.
pub const UNINSTALL: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
/// tapust's own key: MSYS2's root, which tapust.exe reads to find GTK.
pub const TAPUST: &str = r"Software\tapust";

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

    pub fn open(root: HKEY, path: &str) -> Option<Key> {
        let mut key = HKEY::default();
        // SAFETY: an out pointer to a key handle.
        let status = unsafe { RegOpenKeyExW(root, &HSTRING::from(path), None, KEY_READ | KEY_WRITE, &mut key) };
        // Read-only, as for HKLM, when writing is not allowed.
        let status = match status {
            ERROR_SUCCESS => status,
            // SAFETY: as above.
            _ => unsafe { RegOpenKeyExW(root, &HSTRING::from(path), None, KEY_READ, &mut key) },
        };
        (status == ERROR_SUCCESS).then_some(Key(key))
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

    pub fn string(&self, name: &str) -> Option<String> {
        let name = HSTRING::from(name);
        let mut size = 0u32;
        // SAFETY: a size query.
        let status = unsafe { RegGetValueW(self.0, None, &name, RRF_RT_REG_SZ, None, None, Some(&mut size)) };
        if status != ERROR_SUCCESS {
            return None;
        }
        let mut buffer = vec![0u16; (size as usize).div_ceil(2)];
        // SAFETY: a buffer of the size asked for.
        let status = unsafe {
            RegGetValueW(self.0, None, &name, RRF_RT_REG_SZ, None, Some(buffer.as_mut_ptr().cast()), Some(&mut size))
        };
        (status == ERROR_SUCCESS).then(|| from_wide(&buffer))
    }

    pub fn subkeys(&self) -> Vec<String> {
        let mut names = Vec::new();
        let mut buffer = [0u16; 256];
        for index in 0.. {
            let mut len = buffer.len() as u32;
            // SAFETY: a buffer of `len` characters.
            let status = unsafe { RegEnumKeyExW(self.0, index, Some(PWSTR(buffer.as_mut_ptr())), &mut len, None, None, None, None) };
            if status != ERROR_SUCCESS {
                break;
            }
            names.push(String::from_utf16_lossy(&buffer[..len as usize]));
        }
        names
    }

    /// The string values: name and data.
    pub fn strings(&self) -> Vec<(String, String)> {
        let mut found = Vec::new();
        let (mut name, mut data) = ([0u16; 512], [0u8; 2048]);
        for index in 0.. {
            let (mut name_len, mut data_len, mut kind) = (name.len() as u32, data.len() as u32, 0u32);
            // SAFETY: buffers of the sizes given.
            let status = unsafe {
                RegEnumValueW(
                    self.0,
                    index,
                    Some(PWSTR(name.as_mut_ptr())),
                    &mut name_len,
                    None,
                    Some(&mut kind),
                    Some(data.as_mut_ptr()),
                    Some(&mut data_len),
                )
            };
            if status != ERROR_SUCCESS {
                break;
            }
            if REG_VALUE_TYPE(kind) == REG_SZ {
                let text: Vec<u16> = data[..data_len as usize].chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
                found.push((String::from_utf16_lossy(&name[..name_len as usize]), from_wide(&text)));
            }
        }
        found
    }

    pub fn delete_value(&self, name: &str) -> Result<(), String> {
        // SAFETY: an open key.
        checked(unsafe { RegDeleteValueW(self.0, &HSTRING::from(name)) }, &format!("cannot remove {name}"))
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

fn from_wide(text: &[u16]) -> String {
    let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
    String::from_utf16_lossy(&text[..end])
}
