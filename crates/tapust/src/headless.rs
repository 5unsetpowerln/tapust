//! Tests that need a display run a test of their own binary in a process
//! of its own, as winit's event loop can be made once per process: on
//! Linux in a headless sway that the test starts, which
//! `TAPUST_TEST_SWAY` names (`sway` by default); on Windows on the desktop
//! the tests run on. The test there starts tapust as `main` does and runs
//! winit's loop while it waits.

use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::process::Child;
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use winit::event_loop::EventLoop;
use winit::platform::pump_events::{EventLoopExtPumpEvents, PumpStatus};
#[cfg(target_os = "linux")]
use winit::platform::wayland::EventLoopBuilderExtWayland;
#[cfg(windows)]
use winit::platform::windows::EventLoopBuilderExtWindows;

use crate::app::{App, Driver};
use crate::layout::Layout;
use crate::mainloop::{self, Call};

/// How long a test waits for what it expects: on Windows, moves through
/// WSL take their time.
const WAIT: Duration = Duration::from_secs(if cfg!(windows) { 20 } else { 5 });
/// How long winit's loop waits for events before the test looks again.
const TICK: Duration = Duration::from_millis(10);

/// Runs the ignored test `name` of this binary in a new headless sway.
#[cfg(target_os = "linux")]
pub fn run(name: &str) {
    let exe = std::env::current_exe().expect("the test binary");
    // target/<profile>/deps/<binary>: the files go under target/tmp.
    let target = exe.ancestors().nth(3).expect("the target directory");
    // Tests run in parallel, each with its own sway; the socket's path must
    // stay within the 108 bytes of a Unix socket address.
    static RUNS: AtomicUsize = AtomicUsize::new(0);
    let run = RUNS.fetch_add(1, Ordering::Relaxed);
    let dir = Dir(target.join("tmp").join(format!("sway-{}-{run}", std::process::id())));
    let dir = &dir.0;
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir.join("config")).expect("the sway directory");
    let sway_config = dir.join("sway.conf");
    // sway runs `exec` once it has started, when clients can show windows.
    let ready = dir.join("ready");
    let config = format!("output HEADLESS-1 resolution 1280x800\nexec touch '{}'\n", ready.display());
    std::fs::write(&sway_config, config).expect("the sway configuration");
    let program = std::env::var_os("TAPUST_TEST_SWAY").unwrap_or_else(|| "sway".into());
    let mut sway = Sway(
        Command::new(&program)
            .arg("-c")
            .arg(&sway_config)
            .env("XDG_RUNTIME_DIR", dir)
            .env("WLR_BACKENDS", "headless")
            .env("WLR_LIBINPUT_NO_DEVICES", "1")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .spawn()
            .unwrap_or_else(|err| panic!("cannot run {program:?} ({err}); set TAPUST_TEST_SWAY to a sway")),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready.exists() {
        if let Some(status) = sway.0.try_wait().expect("sway's status") {
            panic!("{program:?} exited ({status}) before it started; set TAPUST_TEST_SWAY to a sway");
        }
        assert!(Instant::now() < deadline, "{program:?} did not start in 10 s");
        std::thread::sleep(Duration::from_millis(20));
    }
    // The configuration directory is empty: the test gets the defaults.
    let status = Command::new(&exe)
        .args(["--exact", name, "--ignored", "--nocapture", "--test-threads=1"])
        .env("XDG_RUNTIME_DIR", dir)
        .env("WAYLAND_DISPLAY", "wayland-1")
        .env("XDG_CONFIG_HOME", dir.join("config"))
        // The profiles' uses are written in the test's directory, not the user's.
        .env("XDG_STATE_HOME", dir.join("state"))
        // A tmux run without -S has its server in the test's directory, not
        // the user's.
        .env("TMUX_TMPDIR", dir)
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .env_remove("DISPLAY")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .status()
        .expect("the test binary in sway");
    drop(sway);
    assert!(status.success(), "{name} failed in the headless sway ({status})");
}

/// Runs the ignored test `name` of this binary in a process of its own,
/// with a configuration, tmux's server and control pipes of its own. Its
/// windows need the desktop of a signed-in user: in a session without one,
/// as over ssh, wgpu cannot set up their surfaces.
#[cfg(windows)]
pub fn run(name: &str) {
    use std::os::windows::process::CommandExt;
    static RUNS: AtomicUsize = AtomicUsize::new(0);
    let run = format!("{}-{}", std::process::id(), RUNS.fetch_add(1, Ordering::Relaxed));
    let dir = Dir(std::env::temp_dir().join(format!("tapust-test-{run}")));
    let dir = &dir.0;
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir.join("config")).expect("the test's directory");
    let tmux_tmpdir = format!("/tmp/tapust-test-{run}");
    let exe = std::env::current_exe().expect("the test binary");
    let status = Command::new(&exe)
        .args(["--exact", name, "--ignored", "--nocapture", "--test-threads=1"])
        .env("XDG_CONFIG_HOME", dir.join("config"))
        // A tmux run without -S has its server in the test's directory in
        // WSL, which WSL passes on, not in the user's.
        .env("TMUX_TMPDIR", &tmux_tmpdir)
        .env("WSLENV", "TMUX_TMPDIR")
        .env(crate::control::TEST_PIPES, format!(r"\\.\pipe\tapust-test-{run}"))
        .env_remove(crate::control::ENV)
        .status()
        .expect("the test binary");
    // What a test of tmux made there.
    let mut remove = Command::new("wsl.exe");
    remove.args(["-e", "rm", "-rf", "--", &tmux_tmpdir]).creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    let _ = remove.output();
    assert!(status.success(), "{name} failed ({status})");
}

/// Removes the directory it holds when dropped, also when the test fails.
struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Stops the sway it holds when dropped, also when the test fails.
#[cfg(target_os = "linux")]
struct Sway(Child);

#[cfg(target_os = "linux")]
impl Drop for Sway {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// tapust in the test's display: winit's loop and the application handler
/// that builds tapust in it, made as `main` makes them.
pub struct Tapust {
    event_loop: EventLoop<Call>,
    driver: Driver,
}

impl Tapust {
    /// tapust with the windows of `layout`, else one window, whose panes
    /// run `command`, a command line for /bin/sh (on Windows, a command line
    /// as it is), once its windows are open.
    pub fn start(command: &str, layout: Option<Layout>) -> Tapust {
        let config_home = PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").expect("a configuration directory"));
        std::fs::create_dir_all(config_home.join("tapust")).expect("the configuration directory");
        // A JSON string is also a TOML basic string.
        let command = serde_json::to_string(command).expect("a JSON string");
        let mut config = format!("[terminal]\ncommand = {command}\n");
        // On Windows tapust finds shells as profiles, among which a new pane
        // waits for a choice: there the command is the one profile.
        if cfg!(windows) {
            config.push_str(&format!("[profiles]\nlist = [{{ name = \"test\", command = {command} }}]\n"));
        }
        std::fs::write(config_home.join("tapust/config.toml"), config).expect("the configuration");
        font::warm_up();
        // libtest runs the test on a thread of its own.
        let event_loop = EventLoop::<Call>::with_user_event().with_any_thread(true).build().expect("winit's loop");
        let display = event_loop.owned_display_handle();
        let gpu = std::thread::Builder::new().name("gpu".into()).spawn(move || render::Gpu::new(Some(Box::new(display))));
        mainloop::set_proxy(event_loop.create_proxy());
        let mut tapust = Tapust { event_loop, driver: Driver::new(None, layout, gpu.expect("the GPU's thread")) };
        let deadline = Instant::now() + WAIT;
        while tapust.driver.app().is_none() {
            tapust.pump("tapust", deadline);
        }
        let app = tapust.app();
        tapust.wait_until("the windows", || app.windows().iter().all(|w| w.is_open()));
        tapust
    }

    pub fn app(&self) -> Rc<App> {
        self.driver.app().expect("tapust")
    }

    /// Runs winit's loop once, where the application handler runs tapust's
    /// timers and idle callbacks; fails after `deadline`.
    fn pump(&mut self, what: &str, deadline: Instant) {
        assert!(Instant::now() < deadline, "no {what} in {WAIT:?}");
        let status = self.event_loop.pump_app_events(Some(TICK), &mut self.driver);
        assert!(matches!(status, PumpStatus::Continue), "winit's loop ended waiting for {what}");
    }

    /// Runs winit's loop until `done`, failing after `WAIT`.
    pub fn wait_until(&mut self, what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + WAIT;
        while !done() {
            self.pump(what, deadline);
        }
    }

    /// Runs winit's loop until `count` has not changed for 300 ms.
    #[cfg(target_os = "linux")]
    pub fn settle(&mut self, count: impl Fn() -> u32) {
        let (mut last, mut since) = (count(), Instant::now());
        self.wait_until("a quiet 300 ms", || {
            if count() != last {
                (last, since) = (count(), Instant::now());
            }
            since.elapsed() >= Duration::from_millis(300)
        });
    }
}

/// Quits as tapust does, also when the test failed: the windows and the
/// clipboard's thread go before winit's loop. Dropping the loop joins its
/// pump_events thread, which reads the display only once every thread
/// that prepared to read does, as the clipboard's thread waiting for the
/// display to say something.
impl Drop for Tapust {
    fn drop(&mut self) {
        let Some(app) = self.driver.app() else { return };
        app.close_all();
        let deadline = Instant::now() + WAIT;
        while let PumpStatus::Continue = self.event_loop.pump_app_events(Some(TICK), &mut self.driver) {
            assert!(Instant::now() < deadline, "tapust did not end in {WAIT:?}");
        }
    }
}
