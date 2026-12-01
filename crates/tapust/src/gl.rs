//! OpenGL function loading for GTK's GL contexts: EGL contexts on Wayland,
//! WGL contexts on Windows.

use std::ffi::CString;

pub use sys::{drop_warm_context, prepare};

/// A glow context for the GL context that is current (GTK makes a GLArea's
/// context current before its realize and render handlers).
pub fn context() -> glow::Context {
    // SAFETY: the loader returns function pointers of the current context.
    unsafe {
        glow::Context::from_loader_function(|name| {
            let name = CString::new(name).expect("GL function name");
            sys::proc_address(&name)
        })
    }
}

#[cfg(unix)]
mod sys {
    use std::ffi::{CStr, c_char, c_void};
    use std::sync::OnceLock;

    use parking_lot::Mutex;

    type GetProcAddress = unsafe extern "C" fn(*const c_char) -> *const c_void;

    /// The function `name` from eglGetProcAddress, which GTK has loaded.
    pub(super) fn proc_address(name: &CStr) -> *const c_void {
        let address = egl(c"eglGetProcAddress");
        assert!(!address.is_null(), "eglGetProcAddress not found");
        // SAFETY: the symbol is eglGetProcAddress, which has this signature.
        let get = unsafe { std::mem::transmute::<*mut c_void, GetProcAddress>(address) };
        // SAFETY: a NUL-terminated name.
        unsafe { get(name.as_ptr()) }
    }

    /// The wl_display of a Wayland display, which lives as long as it.
    #[cfg(target_os = "linux")]
    fn wayland_display(display: &gtk::gdk::Display) -> Option<usize> {
        use gtk::prelude::*;

        let wayland = display.downcast_ref::<gdk_wayland::WaylandDisplay>()?;
        // SAFETY: a Wayland display's wl_display.
        Some(unsafe { gdk_wayland::ffi::gdk_wayland_display_get_wl_display(wayland.as_ptr()) as usize })
    }

    #[cfg(not(target_os = "linux"))]
    fn wayland_display(_: &gtk::gdk::Display) -> Option<usize> {
        None
    }

    /// libEGL's function `name`, or null.
    fn egl(name: &CStr) -> *mut c_void {
        static LIB: OnceLock<usize> = OnceLock::new();
        // SAFETY: dlopen and dlsym with valid C strings.
        unsafe {
            let lib = *LIB.get_or_init(|| libc::dlopen(c"libEGL.so.1".as_ptr(), libc::RTLD_LAZY | libc::RTLD_GLOBAL) as usize);
            if lib == 0 {
                std::ptr::null_mut()
            } else {
                libc::dlsym(lib as *mut c_void, name.as_ptr())
            }
        }
    }

    /// The context the GL thread compiled tapust's programs in, with its
    /// display. Mesa readies its shader compiler as a process compiles its
    /// first program and drops it with the last context, so this one is kept
    /// until a pane's renderer has its own.
    static WARM: Mutex<Option<(usize, usize)>> = Mutex::new(None);

    /// Readies on another thread, as the first window is made, what GTK and
    /// the first pane's renderer would otherwise do on the main thread as it is
    /// shown:
    /// - libglvnd loads the EGL drivers (Mesa's with LLVM, about 20 ms) once per
    ///   process, at the first query of the client extensions;
    /// - EGL gives the display GDK creates for `display` (the Wayland platform,
    ///   the wl_display, no attributes) already initialized, with Mesa's screen
    ///   and its driconf files (about 6 ms);
    /// - Mesa's shader compiler, readied in a context of that display, makes the
    ///   renderer's first program 3 ms faster.
    pub fn prepare(display: &gtk::gdk::Display) {
        let native = wayland_display(display);
        let prepare = move || {
            let functions = [
                c"eglQueryString",
                c"eglGetPlatformDisplay",
                c"eglInitialize",
                c"eglBindAPI",
                c"eglCreateContext",
                c"eglMakeCurrent",
            ]
            .map(egl);
            if functions.iter().any(|f| f.is_null()) {
                return;
            }
            let [query, platform_display, initialize, bind_api, create_context, make_current] = functions;
            // SAFETY: the EGL functions with their signatures and valid
            // arguments; EGL is thread-safe.
            unsafe {
                let query: unsafe extern "C" fn(*const c_void, i32) -> *const c_char = std::mem::transmute(query);
                let platform_display: unsafe extern "C" fn(u32, *mut c_void, *const isize) -> *mut c_void =
                    std::mem::transmute(platform_display);
                let initialize: unsafe extern "C" fn(*mut c_void, *mut i32, *mut i32) -> u32 =
                    std::mem::transmute(initialize);
                let bind_api: unsafe extern "C" fn(u32) -> u32 = std::mem::transmute(bind_api);
                let create_context: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *const i32) -> *mut c_void =
                    std::mem::transmute(create_context);
                let make_current: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void) -> u32 =
                    std::mem::transmute(make_current);
                query(std::ptr::null(), 0x3055); // EGL_EXTENSIONS
                let Some(native) = native else { return };
                let display = platform_display(0x31D8, native as *mut c_void, std::ptr::null()); // EGL_PLATFORM_WAYLAND_EXT
                if display.is_null() || initialize(display, std::ptr::null_mut(), std::ptr::null_mut()) == 0 {
                    return;
                }
                bind_api(0x30A2); // EGL_OPENGL_API
                // OpenGL 3.3 core, as the panes' GLArea asks for, without a
                // config or surface.
                let attributes = [0x3098, 3, 0x30FB, 3, 0x30FD, 1, 0x3038];
                let none = std::ptr::null_mut();
                let context = create_context(display, none, none, attributes.as_ptr());
                if context.is_null() {
                    return;
                }
                if make_current(display, none, none, context) != 0 {
                    crate::renderer::warm_up(&super::context());
                    make_current(display, none, none, none);
                }
                *WARM.lock() = Some((display as usize, context as usize));
            }
        };
        let _ = std::thread::Builder::new().name("gl-prepare".into()).spawn(prepare);
    }

    /// Destroys the context `prepare` readied the shader compiler in, once a
    /// renderer has its own.
    pub fn drop_warm_context() {
        let Some((display, context)) = WARM.lock().take() else { return };
        let destroy = egl(c"eglDestroyContext");
        if !destroy.is_null() {
            // SAFETY: eglDestroyContext with the context and its display, which
            // no thread has current.
            unsafe {
                let destroy: unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32 = std::mem::transmute(destroy);
                destroy(display as *mut c_void, context as *mut c_void);
            }
        }
    }
}

#[cfg(windows)]
mod sys {
    use std::ffi::{CStr, c_void};

    /// The function `name` from wglGetProcAddress, which has the functions past
    /// OpenGL 1.1, else from opengl32.dll, which exports the 1.1 ones.
    pub(super) fn proc_address(name: &CStr) -> *const c_void {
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

    /// GDK's WGL contexts need nothing readied ahead.
    pub fn prepare(_: &gtk::gdk::Display) {}

    pub fn drop_warm_context() {}
}
