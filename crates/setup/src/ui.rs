//! The installer's window: what it will do or is doing, a progress bar
//! while it works, and two buttons. The work runs on a thread of its own,
//! which posts its steps and its end to the window.

use std::cell::RefCell;
use std::path::PathBuf;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    COLOR_WINDOW, COLOR_WINDOWTEXT, CreateFontIndirectW, GetSysColor, GetSysColorBrush, HDC, HFONT, SetBkMode,
    SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    ICC_PROGRESS_CLASS, INITCOMMONCONTROLSEX, InitCommonControlsEx, PBM_SETMARQUEE, PBS_MARQUEE, PROGRESS_CLASSW,
};
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRect, BM_SETSTYLE, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW,
    DestroyWindow, DispatchMessageW, GetMessageW, GetSystemMetrics, HICON, IDC_ARROW, IMAGE_ICON, IsDialogMessageW,
    LR_DEFAULTCOLOR, LoadCursorW, LoadImageW, MSG, NONCLIENTMETRICSW, PostMessageW, PostQuitMessage, RegisterClassExW,
    SM_CXICON, SM_CXSCREEN, SM_CXSMICON, SM_CYSCREEN,
    SPI_GETNONCLIENTMETRICS, SW_HIDE, SW_SHOW, SW_SHOWNORMAL, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SendMessageW,
    SetWindowTextW, ShowWindow, SystemParametersInfoW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP,
    WM_CLOSE, WM_COMMAND, WM_CTLCOLORSTATIC, WM_DESTROY, WM_SETFONT, WNDCLASSEXW, WS_CAPTION, WS_CHILD,
    WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::{HSTRING, PCWSTR, w};

use crate::{install, uninstall};

#[derive(Clone, Copy, PartialEq)]
pub enum Task {
    Install,
    Uninstall,
}

impl Task {
    fn title(self) -> &'static str {
        match self {
            Task::Install => "tapust Setup",
            Task::Uninstall => "Uninstall tapust",
        }
    }

    fn question(self) -> &'static str {
        match self {
            Task::Install => {
                "tapust will be installed for you, in your user's programs: no administrator is needed."
            }
            Task::Uninstall => {
                "Uninstall tapust? Your settings stay."
            }
        }
    }

    fn action(self) -> &'static str {
        match self {
            Task::Install => "Install",
            Task::Uninstall => "Uninstall",
        }
    }
}

/// Where the window is.
#[derive(PartialEq)]
enum Stage {
    Asking,
    Working,
    /// tapust.exe, after an install, which the first button opens.
    Done(Option<PathBuf>),
    Failed,
}

struct Window {
    task: Task,
    stage: Stage,
    message: HWND,
    progress: HWND,
    first: HWND,
    second: HWND,
}

thread_local! {
    static WINDOW: RefCell<Option<Window>> = const { RefCell::new(None) };
}

const ID_FIRST: usize = 1;
const ID_SECOND: usize = 2;
/// A step's text: LPARAM is a `Box<String>`.
const WM_STATUS: u32 = WM_APP;
/// The end: LPARAM is a `Box<Result<Option<PathBuf>, String>>`.
const WM_FINISHED: u32 = WM_APP + 1;

/// Shows the window until it closes; after an uninstall, removes the
/// uninstaller itself.
pub fn run(task: Task) {
    // SAFETY: Win32 calls on this thread, which owns the window.
    unsafe {
        let controls = INITCOMMONCONTROLSEX { dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_PROGRESS_CLASS };
        let _ = InitCommonControlsEx(&controls);
        let Ok(instance) = GetModuleHandleW(None) else { return };
        // tapust's icon, the installer's icon resource 1 (build.rs), at the
        // sizes of the taskbar and of the title bar.
        let icon = |metric| {
            let side = GetSystemMetrics(metric);
            // MAKEINTRESOURCE(1): a resource's number in the place of its name.
            let name = PCWSTR(std::ptr::without_provenance(1));
            let image = LoadImageW(Some(instance.into()), name, IMAGE_ICON, side, side, LR_DEFAULTCOLOR);
            image.map(|image| HICON(image.0)).unwrap_or_default()
        };
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(procedure),
            hInstance: instance.into(),
            hIcon: icon(SM_CXICON),
            hIconSm: icon(SM_CXSMICON),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: GetSysColorBrush(COLOR_WINDOW),
            lpszClassName: w!("tapust-setup"),
            ..Default::default()
        };
        RegisterClassExW(&class);

        let scale = |v: i32| v * GetDpiForSystem() as i32 / 96;
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let mut frame = windows::Win32::Foundation::RECT { left: 0, top: 0, right: scale(480), bottom: scale(172) };
        let _ = AdjustWindowRect(&mut frame, style, false);
        let (width, height) = (frame.right - frame.left, frame.bottom - frame.top);
        let (x, y) = ((GetSystemMetrics(SM_CXSCREEN) - width) / 2, (GetSystemMetrics(SM_CYSCREEN) - height) / 2);
        let Ok(window) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("tapust-setup"),
            &HSTRING::from(task.title()),
            style,
            x,
            y,
            width,
            height,
            None,
            None,
            Some(instance.into()),
            None,
        ) else {
            return;
        };
        let child = |class: PCWSTR, text: &str, style: WINDOW_STYLE, id: usize, rect: [i32; 4]| {
            let [x, y, w, h] = rect.map(scale);
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                &HSTRING::from(text),
                WS_CHILD | WS_VISIBLE | style,
                x,
                y,
                w,
                h,
                Some(window),
                Some(windows::Win32::UI::WindowsAndMessaging::HMENU(id as *mut _)),
                Some(instance.into()),
                None,
            )
            .unwrap_or_default()
        };
        let message = child(w!("STATIC"), task.question(), WINDOW_STYLE(0), 0, [20, 20, 440, 84]);
        let progress = child(PROGRESS_CLASSW, "", WINDOW_STYLE(PBS_MARQUEE), 0, [20, 104, 440, 14]);
        ShowWindow(progress, SW_HIDE).ok().ok();
        let first = child(w!("BUTTON"), task.action(), WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32), ID_FIRST, [252, 128, 104, 28]);
        let second = child(w!("BUTTON"), "Cancel", WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON as u32), ID_SECOND, [364, 128, 96, 28]);

        let mut metrics = NONCLIENTMETRICSW { cbSize: size_of::<NONCLIENTMETRICSW>() as u32, ..Default::default() };
        if SystemParametersInfoW(
            SPI_GETNONCLIENTMETRICS,
            metrics.cbSize,
            Some((&raw mut metrics).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
        {
            let font: HFONT = CreateFontIndirectW(&metrics.lfMessageFont);
            for control in [message, first, second] {
                SendMessageW(control, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
            }
        }
        WINDOW.with_borrow_mut(|w| *w = Some(Window { task, stage: Stage::Asking, message, progress, first, second }));
        let _ = ShowWindow(window, SW_SHOWNORMAL);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            // Enter presses the default button, Tab moves between the buttons.
            if !IsDialogMessageW(window, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
    let uninstalled = WINDOW.with_borrow(|w| w.as_ref().is_some_and(|w| w.task == Task::Uninstall && matches!(w.stage, Stage::Done(_))));
    if uninstalled {
        uninstall::finish();
    }
}

fn set_text(control: HWND, text: &str) {
    // SAFETY: a control of this thread's window.
    let _ = unsafe { SetWindowTextW(control, &HSTRING::from(text)) };
}

fn enable(control: HWND, on: bool) {
    // SAFETY: as above.
    let _ = unsafe { EnableWindow(control, on) };
}

fn show(control: HWND, on: bool) {
    // SAFETY: as above.
    let _ = unsafe { ShowWindow(control, if on { SW_SHOW } else { SW_HIDE }) };
}

/// Starts the work on a thread of its own.
fn start(window: HWND, w: &mut Window) {
    w.stage = Stage::Working;
    enable(w.first, false);
    enable(w.second, false);
    show(w.progress, true);
    // SAFETY: the progress bar of this thread's window.
    unsafe { SendMessageW(w.progress, PBM_SETMARQUEE, Some(WPARAM(1)), Some(LPARAM(30))) };
    let task = w.task;
    let target = window.0 as usize;
    std::thread::spawn(move || {
        let post = |message: u32, payload: LPARAM| {
            // SAFETY: the window outlives the work, which it waits for: its
            // close does nothing while it works.
            let _ = unsafe { PostMessageW(Some(HWND(target as *mut _)), message, WPARAM(0), payload) };
        };
        let status = |text: &str| post(WM_STATUS, LPARAM(Box::into_raw(Box::new(text.to_owned())) as isize));
        let result = match task {
            Task::Install => install::run(&status).map(Some),
            Task::Uninstall => uninstall::run(&status).map(|()| None),
        };
        post(WM_FINISHED, LPARAM(Box::into_raw(Box::new(result)) as isize));
    });
}

fn finished(w: &mut Window, result: Result<Option<PathBuf>, String>) {
    show(w.progress, false);
    match result {
        Ok(exe) => {
            let text = match w.task {
                Task::Install => "tapust is installed. Start it from the Start menu.",
                Task::Uninstall => "tapust is uninstalled.",
            };
            set_text(w.message, text);
            show(w.first, exe.is_some());
            set_text(w.first, "Open tapust");
            w.stage = Stage::Done(exe);
        }
        Err(err) => {
            set_text(w.message, &format!("{} failed: {err}.", w.task.action()));
            show(w.first, false);
            w.stage = Stage::Failed;
        }
    }
    enable(w.first, true);
    set_text(w.second, "Close");
    enable(w.second, true);
    // The focus stayed on a button disabled while working: Enter and the
    // focus go to the button shown first, Open tapust or else Close.
    let (default, other) = if matches!(w.stage, Stage::Done(Some(_))) { (w.first, w.second) } else { (w.second, w.first) };
    // SAFETY: the window's own buttons.
    unsafe {
        SendMessageW(default, BM_SETSTYLE, Some(WPARAM(BS_DEFPUSHBUTTON as usize)), Some(LPARAM(1)));
        SendMessageW(other, BM_SETSTYLE, Some(WPARAM(BS_PUSHBUTTON as usize)), Some(LPARAM(1)));
        let _ = SetFocus(Some(default));
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        WM_STATUS => {
            // SAFETY: start's thread posted a boxed String.
            let text = unsafe { Box::from_raw(lparam.0 as *mut String) };
            WINDOW.with_borrow(|w| w.as_ref().map(|w| set_text(w.message, &text)));
            LRESULT(0)
        }
        WM_FINISHED => {
            // SAFETY: start's thread posted the boxed result.
            let result = unsafe { Box::from_raw(lparam.0 as *mut Result<Option<PathBuf>, String>) };
            WINDOW.with_borrow_mut(|w| w.as_mut().map(|w| finished(w, *result)));
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xffff;
            let close = WINDOW.with_borrow_mut(|w| {
                let Some(w) = w.as_mut() else { return false };
                match (&w.stage, id) {
                    (Stage::Asking, ID_FIRST) => {
                        start(window, w);
                        false
                    }
                    (Stage::Done(Some(exe)), ID_FIRST) => {
                        // SAFETY: a NUL-terminated path.
                        unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(exe.as_os_str()), None, None, SW_SHOWNORMAL) };
                        true
                    }
                    (Stage::Working, _) => false,
                    (_, ID_SECOND) => true,
                    _ => false,
                }
            });
            if close {
                // SAFETY: this thread's window.
                let _ = unsafe { DestroyWindow(window) };
            }
            LRESULT(0)
        }
        // The work cannot stop halfway: closing waits for its end.
        WM_CLOSE => {
            let working = WINDOW.with_borrow(|w| w.as_ref().is_some_and(|w| w.stage == Stage::Working));
            if !working {
                // SAFETY: as above.
                let _ = unsafe { DestroyWindow(window) };
            }
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC => {
            // The message on the window's background, not a dialog's.
            // SAFETY: the DC the control draws with.
            unsafe {
                let dc = HDC(wparam.0 as *mut _);
                SetBkMode(dc, TRANSPARENT);
                SetTextColor(dc, COLORREF(GetSysColor(COLOR_WINDOWTEXT)));
                LRESULT(GetSysColorBrush(COLOR_WINDOW).0 as isize)
            }
        }
        WM_DESTROY => {
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: the default handling of this window's messages.
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}
