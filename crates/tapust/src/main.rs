mod action;
mod app;
mod bindings;
mod clipboard;
mod compose;
mod config;
mod control;
mod copy;
mod edit;
#[cfg(test)]
mod headless;
mod input;
mod layout;
mod links;
mod mainloop;
mod mouse;
mod notifications;
mod palette;
mod pty;
mod scheme;
mod search;
mod selection;
mod shell;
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

fn main() -> Result<(), Box<dyn Error>> {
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
    // The system's fonts and the GPU are set up while the window opens.
    font::warm_up();
    let event_loop = EventLoop::<mainloop::Call>::with_user_event().build()?;
    let display = event_loop.owned_display_handle();
    let gpu = std::thread::Builder::new().name("gpu".into()).spawn(move || render::Gpu::new(Some(Box::new(display))))?;
    mainloop::set_proxy(event_loop.create_proxy());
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
