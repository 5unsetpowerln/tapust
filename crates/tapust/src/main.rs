// tapust is a GUI program on Windows: started from the Start menu or the
// desktop, it opens no console window of its own.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(unix)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    tapust::run()
}

/// On Windows, GTK is MSYS2's, which tapust's installer installs: outside
/// this exe's folder and the DLL search path. This exe imports no GTK; it
/// adds MSYS2's DLL folder to the process's DLL directories and loads
/// tapust_gui.dll, tapust built against GTK, from beside it. PATH, which
/// the panes' programs get, stays the user's.
#[cfg(windows)]
fn main() -> std::process::ExitCode {
    match launcher::run() {
        Ok(code) => std::process::ExitCode::from(code),
        Err(reason) => {
            launcher::show(&format!("tapust cannot start: {reason}."));
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(windows)]
mod launcher {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;

    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::LibraryLoader::{
        AddDllDirectory, GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LoadLibraryExW, SetDefaultDllDirectories,
    };
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};

    /// Where the installer records MSYS2's root, as `Msys2Root`.
    const KEY: &str = r"Software\tapust";

    fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
        s.as_ref().encode_wide().chain([0]).collect()
    }

    /// tapust_gui.dll's exit code: 0, or 1 after it printed why.
    pub fn run() -> Result<u8, String> {
        let bin = msys2_root()?.join(r"ucrt64\bin");
        // SAFETY: plain calls with a NUL-terminated path.
        let added = unsafe {
            SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_DEFAULT_DIRS) != 0
                && !AddDllDirectory(wide(&bin).as_ptr()).is_null()
        };
        if !added {
            return Err(format!("cannot use GTK's folder {} ({})", bin.display(), std::io::Error::last_os_error()));
        }
        let exe = std::env::current_exe().map_err(|err| err.to_string())?;
        let gui = exe.with_file_name("tapust_gui.dll");
        // SAFETY: a full path; its imports resolve in the directories above.
        let module = unsafe { LoadLibraryExW(wide(&gui).as_ptr(), std::ptr::null_mut(), 0) };
        if module.is_null() {
            return Err(format!("cannot load {} ({})", gui.display(), std::io::Error::last_os_error()));
        }
        // SAFETY: the module just loaded, and tapust_gui.dll exports this name.
        let entry = unsafe { GetProcAddress(module, c"tapust_run".as_ptr().cast()) }
            .ok_or_else(|| format!("{} has no tapust_run", gui.display()))?;
        // SAFETY: tapust_run is `extern "C" fn() -> i32` in crates/tapust-gui.
        let entry: extern "C" fn() -> i32 = unsafe { std::mem::transmute(entry) };
        Ok(u8::try_from(entry()).unwrap_or(1))
    }

    fn msys2_root() -> Result<PathBuf, String> {
        let (key, name) = (wide(KEY), wide("Msys2Root"));
        let mut size = 0u32;
        let read = |buffer: *mut u16, size: &mut u32| {
            // SAFETY: NUL-terminated names; `buffer` is null (a size query)
            // or holds `size` bytes.
            unsafe {
                RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), buffer.cast(), size)
            }
        };
        if read(std::ptr::null_mut(), &mut size) != ERROR_SUCCESS {
            return Err("MSYS2, which has its GTK, is not recorded; install tapust again".to_owned());
        }
        let mut buffer = vec![0u16; (size as usize).div_ceil(2)];
        let status = read(buffer.as_mut_ptr(), &mut size);
        if status != ERROR_SUCCESS {
            return Err(format!("cannot read MSYS2's folder ({})", std::io::Error::from_raw_os_error(status as i32)));
        }
        let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
        Ok(PathBuf::from(String::from_utf16_lossy(&buffer[..end])))
    }

    pub fn show(message: &str) {
        // SAFETY: NUL-terminated strings; no owner window.
        unsafe { MessageBoxW(std::ptr::null_mut(), wide(message).as_ptr(), wide("tapust").as_ptr(), MB_OK | MB_ICONERROR) };
    }
}
