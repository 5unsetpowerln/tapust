// tapust is a GUI program on Windows: started from the Start menu or the
// desktop, it opens no console window of its own.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod action;
mod app;
mod bindings;
mod clipboard;
mod compose;
mod config;
mod control;
mod copy;
mod edit;
#[cfg(unix)]
mod handoff;
mod icon;
#[cfg(all(test, target_os = "linux"))]
mod headless;
mod input;
mod layout;
mod links;
mod mainloop;
mod mouse;
mod notifications;
mod palette;
mod profiles;
mod pty;
mod scheme;
mod search;
mod selection;
#[cfg(unix)]
mod shell;
#[cfg(unix)]
mod signals;
mod surface;
mod theme;
mod themes;
mod ui;
mod window;

use std::error::Error;
use std::ffi::OsString;
use std::path::PathBuf;

use winit::event_loop::EventLoop;

#[cfg(unix)]
const USAGE: &str = "usage: tapust [--fork] [--load-layout FILE | -e PROGRAM [ARGS...]]
       tapust --save-layout FILE
       tapust panes
       tapust take [PID]
       tapust back [PID]";
#[cfg(windows)]
const USAGE: &str = "usage: tapust [--fork] [--load-layout FILE | -e PROGRAM [ARGS...]]
       tapust --save-layout FILE";

/// What the command line asks for.
#[derive(Debug, PartialEq)]
enum Cli {
    /// Run with the first pane running `command` instead of the configured
    /// command, or with the windows of the layout file `layout`; with
    /// `fork`, as a process of its own that outlives the command line.
    Run { fork: bool, command: Option<Vec<OsString>>, layout: Option<PathBuf> },
    /// Ask the tapust running this pane to write its layout to the file.
    SaveLayout(PathBuf),
    /// List the panes of this user's tapust processes.
    #[cfg(unix)]
    Panes,
    /// Run tmux in the pane running the process, or in the pane this runs
    /// in, as if it had been started there.
    #[cfg(unix)]
    Take(Option<u32>),
    /// Take the program of the process, or of the pane this runs in, back
    /// from tmux to tapust.
    #[cfg(unix)]
    Back(Option<u32>),
    /// Relay between this terminal and the pane running the process, as
    /// tapust has a tmux pane do.
    #[cfg(unix)]
    Relay(u32),
}

fn parse_args(args: &[OsString]) -> Option<Cli> {
    let fork = args.first().is_some_and(|flag| flag == "--fork");
    let (command, layout) = match &args[usize::from(fork)..] {
        [] => (None, None),
        [flag, file] if flag == "--save-layout" && !fork => return Some(Cli::SaveLayout(file.into())),
        #[cfg(unix)]
        [word] if word == "panes" && !fork => return Some(Cli::Panes),
        #[cfg(unix)]
        [word] if word == "take" && !fork => return Some(Cli::Take(None)),
        #[cfg(unix)]
        [word, pid] if word == "take" && !fork => return pid.to_str()?.parse().ok().map(|pid| Cli::Take(Some(pid))),
        #[cfg(unix)]
        [word] if word == "back" && !fork => return Some(Cli::Back(None)),
        #[cfg(unix)]
        [word, pid] if word == "back" && !fork => return pid.to_str()?.parse().ok().map(|pid| Cli::Back(Some(pid))),
        #[cfg(unix)]
        [word, pid] if word == "relay" && !fork => return pid.to_str()?.parse().ok().map(Cli::Relay),
        [flag, file] if flag == "--load-layout" => (None, Some(file.into())),
        [flag, program @ ..] if flag == "-e" && !program.is_empty() => (Some(program.to_vec()), None),
        _ => return None,
    };
    Some(Cli::Run { fork, command, layout })
}

/// Runs tapust again with `args` in a new session, which has no
/// controlling terminal: closing the terminal the command line ran in
/// sends it no SIGHUP, and it writes nowhere that could go away.
#[cfg(unix)]
fn fork(args: &[OsString]) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let mut command = Command::new(std::env::current_exe()?);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // SAFETY: setsid is async-signal-safe.
    unsafe {
        command.pre_exec(|| match libc::setsid() {
            -1 => Err(std::io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
    command.spawn().map(drop)
}

/// Runs tapust again with `args` detached from the console the command
/// line ran in, so that closing it does not end tapust, in a process group
/// of its own, which gets none of that console's Ctrl+C.
#[cfg(windows)]
fn fork(args: &[OsString]) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS};

    let mut command = Command::new(std::env::current_exe()?);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP).spawn().map(drop)
}

/// The console tapust was started from on Windows, which a GUI program does
/// not get: the command line's messages go there, and tapust leaves it
/// before it opens its windows, so that closing it does not end tapust.
#[cfg(windows)]
mod console {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole, FreeConsole};

    pub fn attach() {
        // SAFETY: tapust has no console of its own; none to attach to is fine.
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }

    pub fn leave() {
        // SAFETY: detaching from the console attached to, if any.
        unsafe { FreeConsole() };
    }

    /// tapust's AppUserModelID, which the installer's Start menu shortcut
    /// carries: the taskbar groups the windows with the shortcut, and the
    /// toasts are tapust's.
    pub fn set_app_id() {
        let id: Vec<u16> = crate::theme::APP_ID.encode_utf16().chain([0]).collect();
        // SAFETY: a NUL-terminated id, set before any window opens.
        unsafe { windows_sys::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(id.as_ptr()) };
    }
}

/// Ends a command that asks the running tapust processes: its error goes
/// to stderr, with the exit status 1.
fn answered(done: Result<(), String>) -> Result<(), Box<dyn Error>> {
    if let Err(err) = done {
        eprintln!("tapust: {err}");
        std::process::exit(1);
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    #[cfg(windows)]
    console::attach();
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let (command, layout) = match parse_args(&args).ok_or(USAGE)? {
        Cli::SaveLayout(file) => return answered(control::save_layout(&file)),
        #[cfg(unix)]
        Cli::Panes => return answered(handoff::list()),
        #[cfg(unix)]
        Cli::Take(pid) => return answered(handoff::take(pid)),
        #[cfg(unix)]
        Cli::Back(pid) => return answered(handoff::back(pid)),
        #[cfg(unix)]
        Cli::Relay(pid) => return answered(handoff::relay_pane(pid)),
        // Read before anything starts, so that a bad file is all that happens.
        Cli::Run { fork: false, command, layout } => {
            (command, layout.map(|file| layout::Layout::read(&file)).transpose()?)
        }
        Cli::Run { fork: true, layout, .. } => {
            if let Some(file) = layout {
                layout::Layout::read(&file)?;
            }
            fork(&args[1..])?;
            return Ok(());
        }
    };
    #[cfg(windows)]
    console::leave();
    #[cfg(windows)]
    console::set_app_id();
    // The system's fonts and the GPU are set up while the window opens.
    font::warm_up();
    let event_loop = EventLoop::<mainloop::Call>::with_user_event().build()?;
    let display = event_loop.owned_display_handle();
    let gpu = std::thread::Builder::new().name("gpu".into()).spawn(move || render::Gpu::new(Some(Box::new(display))))?;
    mainloop::set_proxy(event_loop.create_proxy());
    #[cfg(unix)]
    signals::listen()?;
    let mut driver = app::Driver::new(command, layout, gpu);
    event_loop.run_app(&mut driver)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Cli, parse_args};

    fn parse(args: &[&str]) -> Option<Cli> {
        parse_args(&args.iter().map(Into::into).collect::<Vec<_>>())
    }

    #[test]
    fn command_lines() {
        let run = |fork, command: Option<&[&str]>, layout: Option<&str>| {
            let command = command.map(|words| words.iter().map(Into::into).collect());
            Some(Cli::Run { fork, command, layout: layout.map(Into::into) })
        };
        assert_eq!(parse(&[]), run(false, None, None));
        assert_eq!(parse(&["-e", "vim", "-R"]), run(false, Some(&["vim", "-R"]), None));
        assert_eq!(parse(&["--load-layout", "f"]), run(false, None, Some("f")));
        assert_eq!(parse(&["--save-layout", "f"]), Some(Cli::SaveLayout("f".into())));
        assert_eq!(parse(&["--fork"]), run(true, None, None));
        assert_eq!(parse(&["--fork", "--load-layout", "f"]), run(true, None, Some("f")));
        assert_eq!(parse(&["--fork", "-e", "--fork"]), run(true, Some(&["--fork"]), None));
        #[cfg(unix)]
        assert_eq!(parse(&["panes"]), Some(Cli::Panes));
        #[cfg(unix)]
        assert_eq!(parse(&["relay", "42"]), Some(Cli::Relay(42)));
        #[cfg(unix)]
        assert_eq!(parse(&["take"]), Some(Cli::Take(None)));
        #[cfg(unix)]
        assert_eq!(parse(&["take", "42"]), Some(Cli::Take(Some(42))));
        #[cfg(unix)]
        assert_eq!(parse(&["back"]), Some(Cli::Back(None)));
        #[cfg(unix)]
        assert_eq!(parse(&["back", "42"]), Some(Cli::Back(Some(42))));
        let bad: [&[&str]; 22] = [
            &["-e"],
            &["--load-layout"],
            &["--save-layout"],
            &["--load-layout", "f", "-e", "sh"],
            &["-x"],
            &["--fork", "--save-layout", "f"],
            &["--load-layout", "f", "--fork"],
            &["--fork", "--fork"],
            &["panes", "x"],
            &["--fork", "panes"],
            &["relay"],
            &["relay", "x"],
            &["relay", "1", "2"],
            &["--fork", "relay", "1"],
            &["take", "x"],
            &["take", "1", "2"],
            &["--fork", "take"],
            &["--fork", "take", "1"],
            &["back", "x"],
            &["back", "1", "2"],
            &["--fork", "back"],
            &["--fork", "back", "1"],
        ];
        for bad in bad {
            assert_eq!(parse(bad), None, "{bad:?}");
        }
    }
}
