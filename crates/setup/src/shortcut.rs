//! The Start menu's shortcut to tapust.

use std::path::{Path, PathBuf};

use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IPersistFile};
use windows::Win32::UI::Shell::{FOLDERID_Programs, IShellLinkW, ShellLink};
use windows::core::{HSTRING, Interface};

use crate::sys::known_folder;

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
            shell.cast::<IPersistFile>()?.Save(&HSTRING::from(link.as_os_str()), true)
        }
    };
    made().map_err(|err| format!("cannot make the Start menu's shortcut {}: {}", link.display(), err.message()))
}
