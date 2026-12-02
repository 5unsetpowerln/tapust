// tapust is a GUI program on Windows: started from the Start menu or the
// desktop, it opens no console window of its own.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod attention;
mod bindings;
mod compose;
mod config;
mod control;
mod copy;
mod font;
mod frame;
mod gl;
mod gui;
#[cfg(all(test, target_os = "linux"))]
mod headless;
mod input;
mod layout;
mod links;
mod mouse;
mod notifications;
mod palette;
mod profiles;
mod pty;
mod renderer;
mod scroll;
mod search;
mod selection;
#[cfg(unix)]
mod shell;
mod stylesheet;
mod surface;
mod theme;
mod themes;
mod underline;

use std::error::Error;
use std::ffi::OsString;
use std::path::PathBuf;

use adw::prelude::*;
use gtk::gio;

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
}

fn parse_args(args: &[OsString]) -> Option<Cli> {
    let fork = args.first().is_some_and(|flag| flag == "--fork");
    let (command, layout) = match &args[usize::from(fork)..] {
        [] => (None, None),
        [flag, file] if flag == "--save-layout" && !fork => return Some(Cli::SaveLayout(file.into())),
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
}

fn main() -> Result<(), Box<dyn Error>> {
    #[cfg(windows)]
    console::attach();
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let (command, layout) = match parse_args(&args).ok_or(USAGE)? {
        Cli::SaveLayout(file) => {
            if let Err(err) = control::save_layout(&file) {
                eprintln!("tapust: {err}");
                std::process::exit(1);
            }
            return Ok(());
        }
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
    pty::disable_vulkan();
    stylesheet::take_over();
    // Registered as GTK starts, which needs no fonts until the
    // configuration is read.
    let fonts = std::thread::Builder::new().name("font-register".into()).spawn(font::register_embedded_fonts)?;
    let application = adw::Application::builder()
        .application_id("dev.tapust.tapust")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    // tapust has no resources: without a base path, GtkApplication adds no
    // icon path for the icon theme to scan in each of its directories.
    application.set_resource_base_path(None);
    // Every window's icon, set before GtkApplication starts, which otherwise
    // waits for the icon theme to load to look for one named as the
    // application id. gtk-rs wants GTK started for this, which GTK does not.
    let icon = std::ffi::CString::new(theme::ICON).expect("icon name");
    // SAFETY: a valid C string; GTK copies it.
    unsafe { gtk::ffi::gtk_window_set_default_icon_name(icon.as_ptr()) };
    let command = std::cell::RefCell::new(command);
    let layout = std::cell::RefCell::new(layout);
    let fonts = std::cell::RefCell::new(Some(fonts));
    application.connect_activate(move |application| {
        if let Some(fonts) = fonts.take() {
            let registered = fonts.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            if let Err(err) = registered {
                eprintln!("tapust: cannot register the bundled fonts: {err}");
                application.quit();
                return;
            }
            // fontconfig reads the fonts once: after the bundled ones are in.
            #[cfg(windows)]
            font::lay_out_with_fontconfig();
        }
        gui::App::build(application, command.borrow_mut().take(), layout.borrow_mut().take());
    });
    application.run_with_args::<&str>(&[]);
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
        let bad: [&[&str]; 8] = [
            &["-e"],
            &["--load-layout"],
            &["--save-layout"],
            &["--load-layout", "f", "-e", "sh"],
            &["-x"],
            &["--fork", "--save-layout", "f"],
            &["--load-layout", "f", "--fork"],
            &["--fork", "--fork"],
        ];
        for bad in bad {
            assert_eq!(parse(bad), None, "{bad:?}");
        }
    }
}
