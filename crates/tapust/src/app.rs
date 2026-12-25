//! The application, driven by tmux's model of the `mux` crate on winit's
//! loop: tmux's server, with one window per session.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
#[cfg(unix)]
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use font::Fonts;
use mux::{ModeKeys, PaneId, Server, Session};
use render::Gpu;
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow};
use winit::window::WindowId;

use crate::config::{self, Config, Diagnostic, Theme, WindowTheme, WorkingDirectory};
use crate::control;
use crate::layout::{Layout, Tree};
use crate::mainloop::{self, Call};
use crate::notifications;
use crate::palette;
use crate::surface::{self, Event, Surface};
use crate::window::{DROP_WAIT, TabDrop, Window};

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

/// The GPU, set up on a thread of its own while the first window opens.
enum GpuState {
    Loading(JoinHandle<Result<Gpu, String>>),
    Ready(Gpu),
    Failed(String),
}

/// The application: tmux's server, with one window per session.
pub struct App {
    server: Server,
    windows: RefCell<Vec<Rc<Window>>>,
    /// The window showing each pane, which gets the pane's events.
    owners: RefCell<HashMap<PaneId, Weak<Window>>>,
    /// The directories of a restored layout's panes, which they start in.
    restored_cwds: RefCell<HashMap<PaneId, PathBuf>>,
    /// Surface events waiting for the one being handled, or for their
    /// window's state to be free, in the order they came (see `handle`).
    deferred: RefCell<VecDeque<(PaneId, Event)>>,
    /// A surface event is being handled.
    handling: Cell<bool>,
    /// An idle will handle the deferred events.
    idle_scheduled: Cell<bool>,
    /// The directory tapust started in (working-directory = inherit).
    cwd: PathBuf,
    /// What the next new pane runs instead of the configured command: `-e`
    /// for the first pane, the editor for Open Configuration in New Window.
    command: RefCell<Option<Vec<OsString>>>,
    config: RefCell<Rc<Config>>,
    /// When the last desktop notification was shown and its hash (ghostty's
    /// last_notification_time and last_notification_digest).
    last_notification: Cell<Option<(Instant, u64)>>,
    gpu: RefCell<Option<GpuState>>,
    /// The scale a new window likely gets: the first monitor's.
    first_scale: Cell<f64>,
    /// A tab dropped outside its window, which another window may take.
    tab_drop: RefCell<Option<TabDrop>>,
    /// The interface's cell size by scale.
    ui_cells: RefCell<Vec<(u64, (u32, u32))>>,
}

impl App {
    /// The application with its first window, or the windows of `layout`.
    fn build(command: Option<Vec<OsString>>, layout: Option<Layout>, gpu: GpuState, first_scale: f64) -> Rc<App> {
        let app = Rc::new(App {
            server: Server::new(),
            windows: RefCell::new(Vec::new()),
            owners: RefCell::new(HashMap::new()),
            restored_cwds: RefCell::new(HashMap::new()),
            deferred: RefCell::new(VecDeque::new()),
            handling: Cell::new(false),
            idle_scheduled: Cell::new(false),
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")),
            command: RefCell::new(command),
            config: RefCell::new(Rc::new(Config::default())),
            last_notification: Cell::new(None),
            gpu: RefCell::new(Some(gpu)),
            first_scale: Cell::new(first_scale),
            tab_drop: RefCell::new(None),
            ui_cells: RefCell::new(Vec::new()),
        });
        APP.with(|a| *a.borrow_mut() = Some(app.clone()));
        let (config, diagnostics) = read_config();
        *app.config.borrow_mut() = Rc::new(config);
        apply_tmux_options(&app.server, &app.config());
        let weak = Rc::downgrade(&app);
        notifications::on_present(move |id| {
            if let Some(app) = weak.upgrade() {
                app.present_surface(id);
            }
        });
        // Listening before the first pane starts, which gets the socket.
        if let Err(err) = control::listen(Control(Rc::downgrade(&app))) {
            eprintln!("tapust: {err}");
        }
        match layout {
            Some(layout) => app.restore(&layout),
            None => app.new_window(None),
        }
        // ghostty shows the errors of the configuration it starts with.
        app.show_errors(&diagnostics);
        app
    }

    pub fn config(&self) -> Rc<Config> {
        self.config.borrow().clone()
    }

    pub fn server(&self) -> &Server {
        &self.server
    }

    pub fn prefix(&self) -> Option<mux::Key> {
        self.server.prefix()
    }

    pub fn mode_keys(&self) -> ModeKeys {
        self.server.mode_keys()
    }

    pub fn first_scale(&self) -> f64 {
        self.first_scale.get()
    }

    /// The GPU, waiting for it the first time.
    pub fn gpu(&self) -> Result<Gpu, String> {
        let mut state = self.gpu.borrow_mut();
        if let Some(GpuState::Loading(_)) = &*state {
            let Some(GpuState::Loading(handle)) = state.take() else { unreachable!() };
            *state = Some(match handle.join() {
                Ok(Ok(gpu)) => GpuState::Ready(gpu),
                Ok(Err(err)) => GpuState::Failed(err),
                Err(_) => GpuState::Failed("the GPU's set-up panicked".to_owned()),
            });
        }
        match state.as_ref() {
            Some(GpuState::Ready(gpu)) => Ok(gpu.clone()),
            Some(GpuState::Failed(err)) => Err(err.clone()),
            _ => Err("no GPU".to_owned()),
        }
    }

    /// The interface's fonts: the terminal font at the configured size.
    pub fn ui_fonts(&self, scale: f64) -> Option<Fonts> {
        let config = self.config();
        Fonts::new(config.font_family(), config.font_size, scale).inspect_err(|err| eprintln!("tapust: cannot load fonts: {err}")).ok()
    }

    /// The interface's cell size at `scale`.
    pub fn ui_cell(&self, scale: f64) -> (u32, u32) {
        let key = scale.to_bits();
        if let Some(&(_, cell)) = self.ui_cells.borrow().iter().find(|(k, _)| *k == key) {
            return cell;
        }
        let cell = self.ui_fonts(scale).map_or((8, 16), |f| (f.cell_width, f.cell_height));
        self.ui_cells.borrow_mut().push((key, cell));
        cell
    }

    /// What the configuration sets for the whole application: tmux's
    /// prefix and mode-keys.
    fn apply_config(&self) {
        apply_tmux_options(&self.server, &self.config());
        self.ui_cells.borrow_mut().clear();
    }

    /// ghostty's reload_config: the file read again, and what it sets
    /// applied to the application, every window and every pane, whose
    /// programs go on.
    pub fn reload_config(self: &Rc<Self>) {
        let (config, diagnostics) = read_config();
        let config = Rc::new(config);
        *self.config.borrow_mut() = config.clone();
        self.apply_config();
        let keys = self.server.mode_keys();
        for window in self.windows() {
            let surfaces: Vec<Rc<Surface>> = window.state.borrow().panes.values().map(|p| p.surface.clone()).collect();
            for surface in surfaces {
                surface.apply_config(config.clone());
                surface.set_mode_keys(keys);
            }
            window.reload_interface();
            window.queue_reconcile();
        }
        self.show_errors(&diagnostics);
    }

    /// ghostty's ConfigErrorsDialog: the errors listed, to ignore or to
    /// reload the configuration after fixing them, in the window showing
    /// them, else the active window. An open dialog shows the new errors,
    /// and goes away when there are none.
    fn show_errors(self: &Rc<Self>, diagnostics: &[Diagnostic]) {
        let text: String = diagnostics.iter().map(|d| format!("{d}\n")).collect();
        let text = (!diagnostics.is_empty()).then_some(text);
        let windows = self.windows();
        let shown = windows.iter().find(|w| w.has_errors_dialog());
        let window = shown.or_else(|| windows.iter().find(|w| w.is_active())).or(windows.first());
        if let Some(window) = window {
            window.show_errors(text);
        }
    }

    /// ghostty's open_config: the configuration file, made with a short
    /// header if missing, in the desktop's editor for it, or in a new window
    /// running $VISUAL or $EDITOR (vi without them).
    pub fn open_config(self: &Rc<Self>, new_window: bool) {
        let path = match config::path().and_then(|path| create_config(&path).map(|()| path)) {
            Ok(path) => path,
            Err(err) => {
                self.toast(&err);
                return;
            }
        };
        if !new_window {
            surface::open_default(path.as_os_str());
            return;
        }
        let editor = ["VISUAL", "EDITOR"].iter().find_map(|v| std::env::var_os(v).filter(|e| !e.is_empty()));
        *self.command.borrow_mut() = Some(editor_command(editor, path.as_os_str()));
        self.new_window(None);
    }

    /// A toast in the active window, or the first one.
    fn toast(&self, text: &str) {
        let windows = self.windows();
        if let Some(window) = windows.iter().find(|w| w.is_active()).or(windows.first()) {
            window.toast(text);
        }
    }

    /// The directory of a pane that does not take its parent's: ghostty's
    /// working-directory.
    fn default_cwd(&self) -> PathBuf {
        match &self.config().working_directory {
            WorkingDirectory::Inherit => self.cwd.clone(),
            // ghostty inherits when there is no home directory.
            WorkingDirectory::Home => config::home().unwrap_or_else(|| self.cwd.clone()),
            WorkingDirectory::Path(path) => path.clone(),
        }
    }

    /// new-session in a new window (ghostty's new_window): the first pane
    /// takes the directory and font size of `parent`.
    pub fn new_window(self: &Rc<Self>, parent: Option<PaneId>) {
        let (session, effects) = Session::new(&self.server, parent);
        self.show_session(session, effects);
    }

    /// A window for each of `layout`'s, with its tabs and splits, whose
    /// panes start in their directories.
    fn restore(self: &Rc<Self>, layout: &Layout) {
        for tabs in &layout.windows {
            let mut dirs = Vec::new();
            let trees: Vec<mux::Node> = tabs.iter().map(|tree| tree.to_node(&mut dirs)).collect();
            let (session, effects, panes) = Session::restore(&self.server, &trees);
            let known = panes.into_iter().zip(dirs).filter_map(|(pane, dir)| Some((pane, dir?)));
            self.restored_cwds.borrow_mut().extend(known);
            self.show_session(session, effects);
        }
    }

    /// The windows, tabs and splits, with each pane's directory: its
    /// foreground process's, which a split would start in, or the one it
    /// starts in when its program has not started (a tab not shown yet).
    pub fn layout(&self) -> Layout {
        let windows = self.windows().into_iter().map(|window| {
            let st = window.state.borrow();
            let cwd = |pane| {
                let p = st.panes.get(&pane)?;
                p.io.as_ref().and_then(|io| io.cwd()).or_else(|| Some(p.cwd.clone()))
            };
            let tabs = st.session.windows().into_iter();
            tabs.filter_map(|w| Some(Tree::of(st.session.tree(w.index)?.0, &cwd))).collect::<Vec<_>>()
        });
        Layout { windows: windows.filter(|tabs| !tabs.is_empty()).collect() }
    }

    /// A window showing `session`, whose effects start its panes; the OS
    /// window opens before winit next waits.
    fn show_session(self: &Rc<Self>, session: Session, effects: Vec<mux::Effect>) {
        let window = self.add_window(session);
        window.apply(effects);
        window.reconcile();
        window.start_early();
    }

    pub fn add_window(self: &Rc<Self>, session: Session) -> Rc<Window> {
        let window = Window::build(self, session);
        self.windows.borrow_mut().push(window.clone());
        window
    }

    pub fn remove_window(&self, window: &Rc<Window>) {
        self.windows.borrow_mut().retain(|w| !Rc::ptr_eq(w, window));
    }

    pub fn windows(&self) -> Vec<Rc<Window>> {
        self.windows.borrow().clone()
    }

    fn owner(&self, pane: PaneId) -> Option<Rc<Window>> {
        self.owners.borrow().get(&pane).and_then(Weak::upgrade)
    }

    pub fn set_owner(&self, pane: PaneId, window: &Rc<Window>) {
        self.owners.borrow_mut().insert(pane, Rc::downgrade(window));
    }

    pub fn forget_owner(&self, pane: PaneId) {
        self.owners.borrow_mut().remove(&pane);
    }

    pub fn take_restored_cwd(&self, pane: PaneId) -> Option<PathBuf> {
        self.restored_cwds.borrow_mut().remove(&pane)
    }

    pub fn take_command(&self) -> Option<Vec<OsString>> {
        self.command.take()
    }

    /// The directory the shell of `pane` reported (OSC 7) as it wrote it: a
    /// WSL profile starts in a Linux one.
    pub fn reported_dir(&self, pane: Option<PaneId>) -> Option<String> {
        let pane = pane?;
        let window = self.owner(pane)?;
        let st = window.state.borrow();
        st.panes.get(&pane)?.pwd.clone()
    }

    /// A surface's event goes to the window that shows its pane, one event
    /// at a time. Handling an event can make a surface send another at once
    /// (a resize redraws the copy mode, which reports the selection), and so
    /// can a surface called while a window's state is borrowed: such an
    /// event waits until the one being handled is done, or until the next
    /// idle, so that no handler runs while the state is borrowed. Events
    /// that come while others wait queue behind them. A deferred event
    /// counts as handled.
    pub fn handle(self: &Rc<Self>, pane: PaneId, event: Event) -> bool {
        let Some(window) = self.owner(pane) else { return false };
        if self.handling.get() || !self.deferred.borrow().is_empty() || window.state.try_borrow_mut().is_err() {
            self.defer(pane, event);
            return true;
        }
        self.handling.set(true);
        let handled = window.handle(event);
        self.handling.set(false);
        self.handle_deferred();
        handled
    }

    fn defer(self: &Rc<Self>, pane: PaneId, event: Event) {
        self.deferred.borrow_mut().push_back((pane, event));
        // The event being handled handles the deferred ones when it is done.
        if !self.handling.get() && !self.idle_scheduled.replace(true) {
            let weak = Rc::downgrade(self);
            mainloop::idle_once(move || {
                if let Some(app) = weak.upgrade() {
                    app.idle_scheduled.set(false);
                    app.handle_deferred();
                }
            });
        }
    }

    /// The deferred events in order, each with the ones it defers in turn.
    fn handle_deferred(self: &Rc<Self>) {
        let events = std::mem::take(&mut *self.deferred.borrow_mut());
        for (pane, event) in events {
            self.handle(pane, event);
        }
    }

    fn wake(&self, pane: PaneId) {
        if let Some(window) = self.owner(pane) {
            window.wake(pane);
        }
    }

    /// What a new pane takes from the pane it was made from, in whichever
    /// window that is: the font size, and with `inherit_cwd` the directory
    /// of its foreground process; else the configured ones.
    pub fn origin(&self, parent: Option<PaneId>, inherit_cwd: bool) -> (f32, PathBuf) {
        let window = parent.and_then(|p| self.owner(p));
        let st = window.as_ref().map(|w| w.state.borrow());
        let parent = st.as_ref().zip(parent).and_then(|(st, p)| st.panes.get(&p));
        let points = parent.map_or(self.config().font_size, |p| p.surface.font_points());
        let cwd = parent
            .filter(|_| inherit_cwd)
            .and_then(|p| p.io.as_ref())
            .and_then(|io| io.cwd())
            .unwrap_or_else(|| self.default_cwd());
        (points, cwd)
    }

    /// ghostty's Surface.showDesktopNotification: across surfaces, at most
    /// one notification a second and the same one at most every 5 seconds.
    pub fn desktop_notification(&self, surface: &Surface, title: &str, body: &str) {
        let now = Instant::now();
        let digest = notifications::hash(title, body);
        if let Some((last, last_digest)) = self.last_notification.get() {
            let since = now - last;
            if since < Duration::from_secs(1) || (last_digest == digest && since < Duration::from_secs(5)) {
                return;
            }
        }
        self.last_notification.set(Some((now, digest)));
        surface.send_desktop_notification(title, body);
    }

    /// ghostty's app.present-surface: the window with the notification's
    /// surface presents it.
    pub fn present_surface(&self, id: u64) {
        if id == 0 {
            return;
        }
        for window in self.windows() {
            if window.present_surface(id) {
                return;
            }
        }
    }

    /// ghostty's Application.quit, asking once when a pane of any window
    /// needs it: every window closes with its session (kill-server), and
    /// the application ends with the last one.
    pub fn quit(self: &Rc<Self>) {
        let windows = self.windows();
        if !windows.iter().any(|w| w.needs_confirm()) {
            self.close_all();
            return;
        }
        if let Some(window) = windows.iter().find(|w| w.is_active()).or(windows.first()) {
            window.ask_quit();
        }
    }

    pub fn close_all(&self) {
        for window in self.windows() {
            window.close();
        }
    }

    /// ghostty's jump commands for the command palette: one for every
    /// terminal of every window, under its title override or title.
    pub fn focus_entries(&self) -> Vec<palette::Entry> {
        let mut entries = Vec::new();
        for window in self.windows() {
            let shown = window.shown_panes();
            let st = window.state.borrow();
            // A pane hidden by a zoomed split cannot be presented.
            for (_, p) in st.panes.iter().filter(|(id, _)| shown.contains(id)) {
                let title = p.title_override.as_deref().unwrap_or(&p.title);
                entries.push(palette::focus(p.surface.id, title, p.pwd.as_deref()));
            }
        }
        entries
    }

    /// A tab dragged out of `window` was let go outside it: another tapust
    /// window the pointer comes to right away takes it, else it goes to a
    /// new window.
    pub fn drop_tab(self: &Rc<Self>, window: &Rc<Window>, id: u32) {
        *self.tab_drop.borrow_mut() = Some(TabDrop { from: Rc::downgrade(window), id, until: Instant::now() + DROP_WAIT });
        let weak = Rc::downgrade(self);
        mainloop::timeout_once(DROP_WAIT, move || {
            let Some(app) = weak.upgrade() else { return };
            let Some(drop) = app.tab_drop.take() else { return };
            if let Some(from) = drop.from.upgrade() {
                from.tab_to_new_window(drop.id);
            }
        });
    }

    /// The pointer came to `window`: a tab let go elsewhere just before
    /// goes there.
    pub fn offer_drop(&self, window: &Rc<Window>) {
        let taken = {
            let mut pending = self.tab_drop.borrow_mut();
            match pending.as_ref() {
                Some(drop) if drop.until > Instant::now() && !drop.from.upgrade().is_some_and(|f| Rc::ptr_eq(&f, window)) => pending.take(),
                _ => None,
            }
        };
        if let Some(drop) = taken
            && let Some(from) = drop.from.upgrade()
        {
            window.take_tab(&from, drop.id);
        }
    }
}

/// The configuration file read over the theme: a light and dark theme pair
/// takes the side window-theme names, the light one unless it is dark.
fn read_config() -> (Config, Vec<Diagnostic>) {
    let (config, diagnostics) = config::load(&font::family_exists, false);
    if config.theme.as_ref().is_some_and(Theme::conditional) && config.window_theme == WindowTheme::Dark {
        return config::load(&font::family_exists, true);
    }
    (config, diagnostics)
}

/// Closes every window, as a request to stop from outside asks.
#[cfg(unix)]
pub fn close_all() {
    let app = APP.with(|a| a.borrow().clone());
    if let Some(app) = app {
        app.close_all();
    }
}

/// Runs on the main thread when the system's profiles were found to have
/// changed: the open profile lists and command palettes show them.
pub fn profiles_found() {
    let app = APP.with(|a| a.borrow().clone());
    if let Some(app) = app {
        for window in app.windows() {
            window.profiles_found();
        }
    }
}

/// tapust's answers to the requests of its control socket.
struct Control(Weak<App>);

impl control::Host for Control {
    fn save_layout(&self, path: &Path) -> Result<(), String> {
        self.0.upgrade().ok_or("tapust is ending")?.layout().write(path)
    }

    #[cfg(unix)]
    fn panes(&self) -> Vec<control::PaneInfo> {
        let windows = self.0.upgrade().map(|app| app.windows()).unwrap_or_default();
        windows.iter().flat_map(|window| window.handoff_panes()).collect()
    }

    #[cfg(unix)]
    fn give(&self, pid: u32) -> Result<crate::pty::Handoff, String> {
        let windows = self.0.upgrade().ok_or("tapust is ending")?.windows();
        windows.iter().find_map(|window| window.give_pane(pid)).unwrap_or_else(|| Err(format!("no pane runs {pid}")))
    }

    #[cfg(unix)]
    fn settle(&self, pid: u32, taken: bool) {
        let windows = self.0.upgrade().map(|app| app.windows()).unwrap_or_default();
        let _ = windows.iter().any(|window| window.settle_pane(pid, taken));
    }

    #[cfg(unix)]
    fn tmux(&self, pid: u32) -> Result<control::Moving, String> {
        let windows = self.0.upgrade().ok_or("tapust is ending")?.windows();
        windows.iter().find_map(|window| window.tmux_pane(pid)).unwrap_or_else(|| Err(format!("no pane runs {pid}")))
    }

    /// The window whose pane shows tmux for the program takes it back into
    /// that pane; else it comes into a new tab of the focused window, or
    /// else of the first.
    #[cfg(unix)]
    fn back(&self, pid: u32) -> Result<control::Moving, String> {
        let windows = self.0.upgrade().ok_or("tapust is ending")?.windows();
        if windows.iter().any(|window| window.runs(pid)) {
            return Err(format!("{pid} runs in a pane of tapust already"));
        }
        if let Some(moving) = windows.iter().find_map(|window| window.back_pane(pid)) {
            return moving;
        }
        let window = windows.iter().find(|window| window.has_focus()).or_else(|| windows.first());
        window.ok_or("tapust has no window")?.back_here(pid)
    }
}

/// Runs `f` on the main thread with the window of `pane`, if it still has
/// one.
#[cfg(unix)]
pub fn with_window_of(pane: PaneId, f: impl FnOnce(&Rc<Window>) + Send + 'static) {
    mainloop::call(move || {
        let app = APP.with(|a| a.borrow().clone());
        if let Some(window) = app.and_then(|app| app.owner(pane)) {
            f(&window);
        }
    });
}

/// Runs `f` on the main thread with the window that waits for the program
/// `pid` to come back, if one does.
#[cfg(unix)]
pub fn with_window_awaiting(pid: u32, f: impl FnOnce(&Rc<Window>) + Send + 'static) {
    mainloop::call(move || {
        let app = APP.with(|a| a.borrow().clone());
        if let Some(window) = app.and_then(|app| app.windows().into_iter().find(|window| window.awaits_back(pid))) {
            f(&window);
        }
    });
}

/// Runs on the main thread when a pane's I/O thread has news.
pub fn wake(pane: PaneId) {
    let app = APP.with(|a| a.borrow().clone());
    if let Some(app) = app {
        app.wake(pane);
    }
}

/// The tmux options the configuration sets on the server.
fn apply_tmux_options(server: &Server, config: &Config) {
    server.set_prefix(config.tmux_prefix);
    server.set_mode_keys(mode_keys(config));
    server.set_copy_action(config.tmux_copy_action);
}

/// tmux-mode-keys, else tmux's main's choice from $VISUAL or $EDITOR.
fn mode_keys(config: &Config) -> ModeKeys {
    config.tmux_mode_keys.unwrap_or_else(|| {
        let (visual, editor) = (std::env::var_os("VISUAL"), std::env::var_os("EDITOR"));
        ModeKeys::from_env(visual.as_deref(), editor.as_deref())
    })
}

/// The header of a configuration file Open Configuration makes.
const CONFIG_HEADER: &str = "# tapust configuration, in TOML: tables of settings, such as
#
#   [font]
#   size = 13
#
# Reload Configuration (in the menu or the command palette) applies changes.
";

/// Makes the configuration file with its header unless there is one.
fn create_config(path: &Path) -> Result<(), String> {
    let make = || -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        match std::fs::OpenOptions::new().write(true).create_new(true).open(path) {
            Ok(mut file) => std::io::Write::write_all(&mut file, CONFIG_HEADER.as_bytes()),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            Err(err) => Err(err),
        }
    };
    make().map_err(|err| format!("Cannot create {}: {err}", path.display()))
}

/// The command that edits `file` with `editor` (VISUAL or EDITOR): a
/// command line for /bin/sh, by default vi.
#[cfg(unix)]
fn editor_command(editor: Option<OsString>, file: &std::ffi::OsStr) -> Vec<OsString> {
    let mut line = editor.unwrap_or_else(|| "vi".into());
    line.push(" ");
    line.push(shell_quote(file));
    vec!["/bin/sh".into(), "-c".into(), line]
}

/// The command that edits `file` with `editor` (VISUAL or EDITOR, whose
/// words are the program and its arguments), by default Notepad.
#[cfg(windows)]
fn editor_command(editor: Option<OsString>, file: &std::ffi::OsStr) -> Vec<OsString> {
    let editor = editor.map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|| "notepad.exe".to_owned());
    editor.split_whitespace().map(OsString::from).chain([file.to_owned()]).collect()
}

/// `word` quoted for /bin/sh.
#[cfg(unix)]
fn shell_quote(word: &std::ffi::OsStr) -> OsString {
    let mut quoted = b"'".to_vec();
    for &b in word.as_bytes() {
        if b == b'\'' {
            quoted.extend_from_slice(b"'\\''");
        } else {
            quoted.push(b);
        }
    }
    quoted.push(b'\'');
    OsString::from_vec(quoted)
}

/// winit's application: builds tapust once the loop runs, opens the
/// windows the model made, and runs tapust's timers between events.
pub struct Driver {
    app: Option<Rc<App>>,
    start: Option<(Option<Vec<OsString>>, Option<Layout>, GpuState)>,
}

impl Driver {
    pub fn new(command: Option<Vec<OsString>>, layout: Option<Layout>, gpu: JoinHandle<Result<Gpu, String>>) -> Driver {
        Driver { app: None, start: Some((command, layout, GpuState::Loading(gpu))) }
    }

    fn window(&self, id: WindowId) -> Option<Rc<Window>> {
        self.app.as_ref()?.windows().into_iter().find(|w| w.id() == Some(id))
    }

    /// tapust, once the loop has built it.
    #[cfg(all(test, target_os = "linux"))]
    pub fn app(&self) -> Option<Rc<App>> {
        self.app.clone()
    }
}

impl ApplicationHandler<Call> for Driver {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if let Some((command, layout, gpu)) = self.start.take() {
            let scale = event_loop.available_monitors().next().map_or(1.0, |m| m.scale_factor());
            let config = config::load(&font::family_exists, false).0;
            font::Fonts::preload(config.font_family(), config.font_size, scale);
            self.app = Some(App::build(command, layout, gpu, scale));
            self.about_to_wait(event_loop);
        }
    }

    fn user_event(&mut self, _: &ActiveEventLoop, call: Call) {
        call();
    }

    fn window_event(&mut self, _: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if let Some(window) = self.window(id) {
            window.event(event);
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let Some(app) = self.app.clone() else { return };
        let mut next = mainloop::dispatch();
        for window in app.windows() {
            if window.is_closing() {
                continue;
            }
            if !window.is_open()
                && let Err(err) = window.open(event_loop)
            {
                eprintln!("tapust: {err}");
                event_loop.exit();
                return;
            }
            if let Some(at) = window.sync() {
                next = Some(next.map_or(at, |n| n.min(at)));
            }
        }
        // Opening a window and syncing may have queued work.
        if let Some(at) = mainloop::dispatch() {
            next = Some(next.map_or(at, |n| n.min(at)));
        }
        if app.windows().is_empty() {
            event_loop.exit();
            return;
        }
        event_loop.set_control_flow(match next {
            Some(at) => ControlFlow::WaitUntil(at),
            None => ControlFlow::Wait,
        });
    }

    fn exiting(&mut self, _: &ActiveEventLoop) {
        control::remove();
        crate::clipboard::close();
        APP.with(|a| a.borrow_mut().take());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mux::CopyAction;

    #[test]
    fn the_configuration_sets_the_copy_action() {
        let server = Server::new();
        let config = Config { tmux_copy_action: CopyAction::CopySelectionNoClear, ..Config::default() };
        apply_tmux_options(&server, &config);
        assert_eq!(server.copy_action(), CopyAction::CopySelectionNoClear);
        apply_tmux_options(&server, &Config::default());
        assert_eq!(server.copy_action(), CopyAction::CopyPipeAndCancel);
    }
}
