//! Uninstalling tapust: its files and its registrations. The user's
//! settings stay, as other apps leave theirs.

use std::io::ErrorKind;
use std::path::Path;

use crate::install::{directory, in_use};
use crate::shortcut;
use crate::sys::{UNINSTALL, delete_tree};

pub fn run(status: &dyn Fn(&str)) -> Result<(), String> {
    status("Removing tapust...");
    let dir = directory()?;
    // First, as a running tapust holds it: then nothing else goes yet.
    remove(&dir.join("tapust.exe"))?;
    remove(&shortcut::path()?)?;
    delete_tree(&format!(r"{UNINSTALL}\tapust"))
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

/// Removes a file; one that is not there is fine.
fn remove(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Err(err) if err.kind() != ErrorKind::NotFound => {
            Err(in_use(path, &err).unwrap_or_else(|| format!("cannot remove {}: {err}", path.display())))
        }
        _ => Ok(()),
    }
}
