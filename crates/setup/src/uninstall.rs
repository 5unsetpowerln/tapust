//! Uninstalling tapust: its files, its registrations and the fonts it
//! installed for this user. MSYS2 and its GTK stay, as other programs may
//! use them, and so do the user's settings, as other apps leave theirs.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use windows::Win32::Graphics::Gdi::RemoveFontResourceW;
use windows::Win32::System::Registry::HKEY_CURRENT_USER;
use windows::Win32::UI::Shell::FOLDERID_LocalAppData;
use windows::core::HSTRING;

use crate::install::{directory, in_use};
use crate::shortcut;
use crate::sys::{Key, TAPUST, UNINSTALL, delete_tree, known_folder};

/// The user's fonts, where tapust installs its bundled ones (font.rs).
const FONTS: &str = r"Software\Microsoft\Windows NT\CurrentVersion\Fonts";

pub fn run(status: &dyn Fn(&str)) -> Result<(), String> {
    status("Removing tapust...");
    let dir = directory()?;
    // First, as a running tapust holds them: then nothing else goes yet.
    for name in ["tapust.exe", "tapust_gui.dll"] {
        remove(&dir.join(name))?;
    }
    remove(&shortcut::path()?)?;
    delete_tree(TAPUST)?;
    delete_tree(&format!(r"{UNINSTALL}\tapust"))?;
    remove_fonts()
}

/// After the window closed: the uninstaller itself, which is running, and
/// its folder.
pub fn finish() {
    let Ok(dir) = directory() else { return };
    // The exe moves to %TEMP%, deleted once it exits.
    if self_replace::self_delete_outside_path(&dir).is_ok() {
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The fonts tapust installed: files named tapust-*.ttf in the user's
/// fonts, each with its registry value.
fn remove_fonts() -> Result<(), String> {
    let fonts = known_folder(&FOLDERID_LocalAppData)?.join(r"Microsoft\Windows\Fonts");
    let Some(key) = Key::open(HKEY_CURRENT_USER, FONTS) else { return Ok(()) };
    for (name, file) in key.strings() {
        let path = PathBuf::from(&file);
        let tapust = path.parent() == Some(&fonts)
            && path.file_name().is_some_and(|file| file.to_string_lossy().starts_with("tapust-"));
        if tapust {
            // SAFETY: a NUL-terminated path; removing a font not added is fine.
            unsafe {
                let _ = RemoveFontResourceW(&HSTRING::from(path.as_os_str()));
            }
            key.delete_value(&name)?;
            remove(&path)?;
        }
    }
    Ok(())
}

/// Removes a file; one that is not there is fine.
fn remove(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Err(err) if err.kind() != ErrorKind::NotFound => {
            Err(in_use(path, &err).unwrap_or_else(|| format!("cannot remove {}: {err}", path.display())))
        }
        _ => Ok(()),
    }
}
