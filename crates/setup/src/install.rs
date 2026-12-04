//! Installing tapust for this user: its program, the Start menu's shortcut
//! and the entry in Settings' Apps.

use std::path::{Path, PathBuf};

use windows::Win32::UI::Shell::{FOLDERID_Profile, FOLDERID_UserProgramFiles};

use crate::shortcut;
use crate::sys::{Key, UNINSTALL, known_folder};

static TAPUST_EXE: &[u8] = include_bytes!(env!("TAPUST_EXE"));

/// %LOCALAPPDATA%\Programs\tapust: this user's, so no administrator is needed.
pub fn directory() -> Result<PathBuf, String> {
    Ok(known_folder(&FOLDERID_UserProgramFiles)?.join("tapust"))
}

/// tapust.exe, which the last step's "Open tapust" starts.
pub fn run(status: &dyn Fn(&str)) -> Result<PathBuf, String> {
    status("Installing tapust...");
    let dir = directory()?;
    std::fs::create_dir_all(&dir).map_err(|err| format!("cannot make {}: {err}", dir.display()))?;
    let exe = dir.join("tapust.exe");
    write(&exe, TAPUST_EXE)?;
    let uninstaller = dir.join("uninstall.exe");
    let this = std::env::current_exe().map_err(|err| format!("cannot find the installer: {err}"))?;
    let copied = std::fs::copy(&this, &uninstaller).map_err(|err| format!("cannot write {}: {err}", uninstaller.display()))?;

    shortcut::create(&exe, &known_folder(&FOLDERID_Profile)?)?;
    let app = Key::create(&format!(r"{UNINSTALL}\tapust"))?;
    app.set_string("DisplayName", "tapust")?;
    app.set_string("DisplayVersion", env!("CARGO_PKG_VERSION"))?;
    app.set_string("Publisher", "tapust")?;
    app.set_string("InstallLocation", &dir.to_string_lossy())?;
    app.set_string("DisplayIcon", &exe.to_string_lossy())?;
    app.set_string("UninstallString", &format!("\"{}\" --uninstall", uninstaller.display()))?;
    app.set_dword("NoModify", 1)?;
    app.set_dword("NoRepair", 1)?;
    let size = TAPUST_EXE.len() as u64 + copied;
    app.set_dword("EstimatedSize", u32::try_from(size / 1024).unwrap_or(u32::MAX))?;
    Ok(exe)
}

fn write(path: &Path, data: &[u8]) -> Result<(), String> {
    std::fs::write(path, data).map_err(|err| in_use(path, &err).unwrap_or_else(|| format!("cannot write {}: {err}", path.display())))
}

/// The message for a file a running tapust holds.
pub fn in_use(path: &Path, err: &std::io::Error) -> Option<String> {
    // ERROR_SHARING_VIOLATION and ERROR_ACCESS_DENIED, as a running exe gives.
    matches!(err.raw_os_error(), Some(32 | 5)).then(|| format!("{} is in use: close tapust, then try again", path.display()))
}
