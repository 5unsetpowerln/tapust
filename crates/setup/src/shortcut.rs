//! The Start menu's shortcut to tapust, with tapust's AppUserModelID:
//! Windows shows a toast only from an application a shortcut names, and
//! groups the windows of the process that sets the same id with it.

use std::path::{Path, PathBuf};

use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PVCHF_DEFAULT, PropVariantChangeType};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IPersistFile};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{FOLDERID_Programs, IShellLinkW, ShellLink};
use windows::core::{HSTRING, Interface};

use crate::sys::known_folder;

/// tapust's AppUserModelID (theme::APP_ID in tapust).
const APP_ID: &str = "dev.tapust.tapust";

/// tapust.lnk in this user's Start menu programs.
pub fn path() -> Result<PathBuf, String> {
    Ok(known_folder(&FOLDERID_Programs)?.join("tapust.lnk"))
}

/// Makes the shortcut, to `target` started in `directory`.
pub fn create(target: &Path, directory: &Path) -> Result<(), String> {
    let link = path()?;
    let made = || -> windows::core::Result<()> {
        // SAFETY: COM on this thread, then a shell link object's methods.
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
            let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            shell.SetPath(&HSTRING::from(target.as_os_str()))?;
            shell.SetWorkingDirectory(&HSTRING::from(directory.as_os_str()))?;
            shell.SetDescription(&HSTRING::from("tapust terminal"))?;
            // The shell reads the id as a wide string (VT_LPWSTR).
            let mut id = PROPVARIANT::default();
            PropVariantChangeType(&mut id, &PROPVARIANT::from(APP_ID), PVCHF_DEFAULT, VT_LPWSTR)?;
            let store: IPropertyStore = shell.cast()?;
            store.SetValue(&PKEY_AppUserModel_ID, &id)?;
            store.Commit()?;
            shell.cast::<IPersistFile>()?.Save(&HSTRING::from(link.as_os_str()), true)
        }
    };
    made().map_err(|err| format!("cannot make the Start menu's shortcut {}: {}", link.display(), err.message()))
}
