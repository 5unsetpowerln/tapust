//! tapust's installer for Windows, and its uninstaller (`--uninstall`, as
//! Settings' Apps runs the copy the installer leaves beside tapust).
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod install;
#[cfg(windows)]
mod msys2;
#[cfg(windows)]
mod shortcut;
#[cfg(windows)]
mod sys;
#[cfg(windows)]
mod ui;
#[cfg(windows)]
mod uninstall;

#[cfg(windows)]
fn main() {
    let uninstall = std::env::args_os().nth(1).is_some_and(|arg| arg == "--uninstall");
    ui::run(if uninstall { ui::Task::Uninstall } else { ui::Task::Install });
}

#[cfg(not(windows))]
fn main() {
    eprintln!("tapust-setup installs tapust on Windows");
    std::process::exit(1);
}
