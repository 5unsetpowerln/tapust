//! OpenGL function loading for GTK's GL contexts: EGL contexts on Wayland,
//! WGL contexts on Windows.

use std::ffi::{CStr, CString, c_void};

/// A glow context for the GL context that is current (GTK makes a GLArea's
/// context current before its realize and render handlers).
pub fn context() -> glow::Context {
    // SAFETY: the loader returns function pointers of the current context.
    unsafe {
        glow::Context::from_loader_function(|name| {
            let name = CString::new(name).expect("GL function name");
            proc_address(&name)
        })
    }
}

/// The function `name` from eglGetProcAddress, which GTK has loaded.
#[cfg(unix)]
fn proc_address(name: &CStr) -> *const c_void {
    use std::ffi::c_char;
    use std::sync::OnceLock;

    type GetProcAddress = unsafe extern "C" fn(*const c_char) -> *const c_void;
    static PROC: OnceLock<usize> = OnceLock::new();
    let address = *PROC.get_or_init(|| {
        // SAFETY: dlopen and dlsym with valid C strings; GTK has already
        // loaded libEGL, so this only finds it.
        unsafe {
            let lib = libc::dlopen(c"libEGL.so.1".as_ptr(), libc::RTLD_LAZY | libc::RTLD_GLOBAL);
            assert!(!lib.is_null(), "libEGL.so.1 is not loaded");
            let sym = libc::dlsym(lib, c"eglGetProcAddress".as_ptr());
            assert!(!sym.is_null(), "eglGetProcAddress not found");
            sym as usize
        }
    });
    // SAFETY: the symbol is eglGetProcAddress, which has this signature.
    let get = unsafe { std::mem::transmute::<usize, GetProcAddress>(address) };
    // SAFETY: a NUL-terminated name.
    unsafe { get(name.as_ptr()) }
}

/// The function `name` from wglGetProcAddress, which has the functions past
/// OpenGL 1.1, else from opengl32.dll, which exports the 1.1 ones.
#[cfg(windows)]
fn proc_address(name: &CStr) -> *const c_void {
    use windows_sys::Win32::Graphics::OpenGL::wglGetProcAddress;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};

    let name = name.as_ptr().cast::<u8>();
    // SAFETY: a NUL-terminated name, with GTK's WGL context current.
    let address = unsafe { wglGetProcAddress(name) }.map_or(0, |f| f as usize);
    // For a function it does not have, wglGetProcAddress may answer 1, 2, 3 or -1.
    if !matches!(address, 0..=3 | usize::MAX) {
        return address as *const c_void;
    }
    // SAFETY: GTK has loaded opengl32.dll; the names are NUL-terminated.
    unsafe {
        let module = GetModuleHandleA(c"opengl32.dll".as_ptr().cast());
        GetProcAddress(module, name).map_or(std::ptr::null(), |f| f as *const c_void)
    }
}
