//! MSYS2, which has GTK for Windows: finding it, installing it, and
//! installing GTK and libadwaita with its pacman.

use std::fs::File;
use std::io::{Seek, SeekFrom};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use windows::Win32::System::Com::Urlmon::URLDownloadToFileW;
use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::core::HSTRING;

use crate::sys::{Key, UNINSTALL};

/// MSYS2's installer, and where it installs MSYS2 when none is there: its
/// documented default (https://www.msys2.org/docs/installer/).
const INSTALLER: &str = "https://repo.msys2.org/distrib/msys2-x86_64-latest.exe";
const DEFAULT_ROOT: &str = r"C:\msys64";
pub const PACKAGES: [&str; 2] = ["mingw-w64-ucrt-x86_64-gtk4", "mingw-w64-ucrt-x86_64-libadwaita"];

fn is_msys2(root: &Path) -> bool {
    root.join(r"usr\bin\pacman.exe").is_file()
}

/// An installed MSYS2's root: one its installer registered (for this user,
/// or all), or one at the default root, as its self-extracting archive
/// leaves it unregistered.
pub fn find() -> Option<PathBuf> {
    let registered = [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE].into_iter().flat_map(|root: HKEY| {
        let Some(uninstall) = Key::open(root, UNINSTALL) else { return Vec::new() };
        uninstall
            .subkeys()
            .into_iter()
            .filter_map(|name| Key::open(root, &format!(r"{UNINSTALL}\{name}")))
            .filter(|app| {
                app.string("DisplayName").as_deref() == Some("MSYS2")
                    && app.string("Publisher").as_deref() == Some("The MSYS2 Developers")
            })
            .filter_map(|app| app.string("InstallLocation").map(PathBuf::from))
            .collect()
    });
    registered.chain([PathBuf::from(DEFAULT_ROOT)]).find(|root| is_msys2(root))
}

/// Downloads MSYS2's installer and runs it unattended into the default root.
pub fn install(log: &Path) -> Result<PathBuf, String> {
    let root = PathBuf::from(DEFAULT_ROOT);
    if root.exists() {
        return Err(format!("{} exists but has no MSYS2 in it; remove it or install MSYS2 there", root.display()));
    }
    let installer = std::env::temp_dir().join("tapust-msys2-x86_64-latest.exe");
    // SAFETY: NUL-terminated URL and path; no callback.
    unsafe { URLDownloadToFileW(None, &HSTRING::from(INSTALLER), &HSTRING::from(installer.as_os_str()), 0, None) }
        .map_err(|err| format!("cannot download MSYS2's installer from {INSTALLER}: {}", err.message()))?;
    let installed = run(
        Command::new(&installer).args(["in", "--confirm-command", "--accept-messages", "--root"]).arg(&root),
        log,
    );
    let _ = std::fs::remove_file(&installer);
    match installed {
        Ok(true) if is_msys2(&root) => Ok(root),
        Ok(_) => Err(format!("MSYS2's installer failed (see {})", log.display())),
        Err(err) => Err(format!("cannot run MSYS2's installer: {err}")),
    }
}

/// Whether GTK and libadwaita are installed in the MSYS2 at `root`.
pub fn has_packages(root: &Path, log: &Path) -> Result<bool, String> {
    run(pacman(root).arg("-Q").args(PACKAGES), log).map_err(|err| format!("cannot run pacman: {err}"))
}

/// Installs GTK and libadwaita with pacman. MSYS2 updates only as a whole,
/// so the packages already there are updated first; an update of its core
/// ends pacman early, and the second one does the rest.
pub fn install_packages(root: &Path, log: &Path) -> Result<(), String> {
    let failed = || format!("pacman failed (see {})", log.display());
    let pacman_ran = |command: &mut Command| run(command, log).map_err(|err| format!("cannot run pacman: {err}"));
    pacman_ran(pacman(root).args(["--noconfirm", "-Syuu"]))?;
    if !pacman_ran(pacman(root).args(["--noconfirm", "-Syuu"]))? {
        return Err(failed());
    }
    if !pacman_ran(pacman(root).args(["--noconfirm", "--needed", "-S"]).args(PACKAGES))? {
        return Err(failed());
    }
    Ok(())
}

/// pacman, run without a login shell: MSYS2's tools first on its PATH, for
/// the hooks it runs.
fn pacman(root: &Path) -> Command {
    let bin = root.join(r"usr\bin");
    let mut path = std::ffi::OsString::from(bin.as_os_str());
    if let Some(inherited) = std::env::var_os("PATH") {
        path.push(";");
        path.push(inherited);
    }
    let mut command = Command::new(bin.join("pacman.exe"));
    command.env("PATH", path);
    command
}

/// Runs `command` without a console window, its output added to the end
/// of `log`: whether it succeeded. The file is opened for writing, not
/// appending: MSYS2's programs did not write to an append-only handle.
fn run(command: &mut Command, log: &Path) -> std::io::Result<bool> {
    let mut out = File::options().create(true).write(true).open(log)?;
    out.seek(SeekFrom::End(0))?;
    let status = command
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdin(Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(out)
        .status()?;
    Ok(status.success())
}
