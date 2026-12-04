//! A tmux-compatible model of sessions: windows, panes and the key tables,
//! reproducing tmux 3.6 defaults with the tmux-pain-control bindings on
//! top. The sessions of one process share a [`Server`], which numbers them
//! and their windows and panes and holds the paste buffers, and windows
//! move between them as with move-window. Panes are split as ghostty splits
//! them: a tree of ratios laid out in pixels with a thin divider, instead
//! of tmux's cell grid with borders. tmux's layout presets and
//! `select-layout -E` are computed on that grid, at the window's size in
//! cells, and given to the tree as ratios.
//!
//! The model does no I/O. It tells the GUI what to do through [`Effect`]s
//! (spawn a shell, resize or destroy a pane, write bytes, run a copy-mode
//! command, exit), and the GUI reads the visible panes and dividers from
//! [`Session::view`]. Copy mode works on the pane's contents, which only
//! the GUI has: the model keeps its key tables, prompts, repeat counts and
//! paste buffers, and the GUI reports what each command did.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Instant;

mod copy;
mod format;
mod keys;
mod layout;
mod paste;
mod prompt;
mod server;
mod session;
mod split;
mod window;

#[cfg(test)]
mod tests;

pub use copy::{CopyAction, CopyCommand, ModeKeys, SearchArg};
pub use keys::{parse_key, prefix_command};
pub use layout::Layout;
pub use server::{DEFAULT_PREFIX, Server};
pub use split::{f16, Node, Split};

use keys::KeyState;
use prompt::Prompt;
use window::Window;

/// Pane identifier (tmux `%N`), never reused within a server.
pub type PaneId = u32;

/// The `word-separators` option.
pub const WORD_SEPARATORS: &str = "!\"#$%&'()*+,-./:;<=>?@[\\]^`{|}~";

/// A rectangle in logical pixels (GTK's widget coordinates), relative to the
/// top-left of a window's split tree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

/// A key after keyboard layout processing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub code: KeyCode,
    pub mods: Mods,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KeyCode {
    /// A character key with Shift already applied (`'H'`, `'|'`, `'_'`), so
    /// `Mods::shift` is not set for characters. Control combinations are the
    /// base character with `ctrl` (`C-b` is `Char('b')` + ctrl).
    Char(char),
    Enter,
    Escape,
    Tab,
    Backspace,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    F(u8),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Mods {
    pub ctrl: bool,
    /// Alt (tmux `M-`).
    pub meta: bool,
    /// Only meaningful for non-character keys (`S-Up`, `BTab`).
    pub shift: bool,
}

/// What the GUI must do after the model changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// A new pane: make its surface, and start a shell once GTK gives it a
    /// size. `parent` is the pane it was made from (the split pane, the
    /// active pane of the window current at new-window, or the pane a new
    /// session was asked for from), which may be in another session; it
    /// takes the parent's font size (ghostty's window-inherit-font-size).
    /// With `inherit_cwd` (`-c "#{pane_current_path}"`) it starts in the
    /// parent's current directory, else in the session's default directory.
    /// `split` tells a pane split from `parent` from the first pane of a
    /// window.
    Spawn { pane: PaneId, parent: Option<PaneId>, inherit_cwd: bool, split: bool },
    /// `resize-pane`: move the divider nearest to `pane` with that
    /// orientation by `cells` cells (negative is left or up), as ghostty's
    /// resize_split does with pixels; the GUI answers with [`Session::resize_split`].
    ResizeSplit { pane: PaneId, horizontal: bool, cells: i32 },
    /// The pane was removed; kill its process and drop it.
    Destroy { pane: PaneId },
    /// `send-prefix`: the key goes to the pane's program as if typed.
    Key { pane: PaneId, key: Key },
    /// `copy-mode`: the pane enters copy mode on a frozen copy of its
    /// screen, with the pane's last search (`search`) to search again.
    CopyMode { pane: PaneId, search: Option<PaneSearch> },
    /// `send -X`: a command for the pane in copy mode, repeated `count`
    /// times where it repeats (the mode's prefix, set by `send -N`). The GUI
    /// reports what it did with [`Session::copy_result`].
    CopyCommand { pane: PaneId, command: CopyCommand, count: u32 },
    /// `paste-buffer`: write `data` to the pane's PTY, between the
    /// bracketed paste fences when `bracket` (`-p`) and the pane asked for
    /// bracketed paste.
    Paste { pane: PaneId, data: Vec<u8>, bracket: bool },
    /// No windows are left: the session is destroyed, and its GUI window
    /// should close.
    Exit,
}

/// Result of offering a key to the multiplexer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyResult {
    /// Not for the multiplexer: encode the key and send it to this pane.
    Forward(PaneId),
    /// Consumed by the multiplexer (possibly with no effects, like the prefix key).
    Handled(Vec<Effect>),
}

/// A prompt or message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Overlay {
    /// `confirm-before`: answered with `y`; any other key cancels.
    Confirm { prompt: String, target: ConfirmTarget },
    /// `command-prompt`: the label, the text being edited, the cursor
    /// position in characters and what the text is for.
    Input { prompt: String, text: String, cursor: usize, kind: InputKind },
    /// `command-prompt -1` or `-N`, answered by keys alone: one key, or
    /// digits up to the next key, which then goes on to the key tables. The
    /// label and the text typed so far.
    Keys { prompt: String, text: String },
    /// `display-message` or an error.
    Message(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmTarget {
    Pane,
    Window,
}

/// What the text of an input prompt is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputKind {
    RenameWindow,
    RenameSession,
    /// A copy-mode search. An incremental one runs on every change, which
    /// the GUI reports with [`Session::prompt_changed`]; `last` is the
    /// pane's last search, which C-r and C-s bring back into an empty prompt.
    Search { forward: bool, incremental: bool, last: String },
    /// goto-line.
    GotoLine,
}

/// A pane's last copy-mode search (tmux's `wp->searchstr` and
/// `wp->searchregex`), which the next copy mode starts with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneSearch {
    pub text: String,
    pub regex: bool,
}

/// What a copy-mode command made: a new paste buffer (paste_add), or text
/// appended to the newest one (append-selection).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Copied {
    New(Vec<u8>),
    Append(Vec<u8>),
}

/// What a copy-mode command did that the model keeps.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CopyResult {
    /// The pane left copy mode (window_pane_reset_mode).
    pub cancel: bool,
    pub copied: Option<Copied>,
    /// The pane's search, when the command searched.
    pub search: Option<PaneSearch>,
}

/// Where new-window puts its window: at the first free index, after the
/// current window (`-a`), or after the last one (`-a -t :{end}`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewAt {
    Free,
    AfterCurrent,
    AfterLast,
}

/// A command of the model, named after the tmux command and flags it
/// reproduces. Every command acts on the current window and its active pane,
/// as a key binding does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// `split-window [-h] [-b] [-f]`, with `-c "#{pane_current_path}"` when
    /// `cwd_of_active`. The new pane gets half of the space, as in ghostty.
    SplitWindow {
        horizontal: bool,
        before: bool,
        full: bool,
        cwd_of_active: bool,
    },
    /// `new-window`, with `-c "#{pane_current_path}"` when `cwd_of_active`,
    /// at `at`.
    NewWindow { cwd_of_active: bool, at: NewAt },
    /// `select-pane -L/-R/-U/-D`.
    SelectPane(Direction),
    /// `select-pane -l` (`last-pane`).
    LastPane,
    /// `select-pane -t :.+`.
    NextPane,
    /// `resize-pane -L/-R/-U/-D adjustment`: moves the nearest divider of that
    /// orientation by `adjustment` cells, as ghostty's resize_split moves it.
    ResizePane(Direction, u32),
    /// `resize-pane -Z`.
    ZoomPane,
    /// `kill-pane`.
    KillPane,
    /// `kill-window`.
    KillWindow,
    /// `break-pane`.
    BreakPane,
    /// `swap-pane -U` (`up`) or `swap-pane -D`.
    SwapPane { up: bool },
    /// `rotate-window` (`-U`) or `rotate-window -D` (`down`).
    RotateWindow { down: bool },
    /// `select-window -t :=index`.
    SelectWindow(u32),
    /// `next-window`.
    NextWindow,
    /// `previous-window`.
    PreviousWindow,
    /// `last-window`.
    LastWindow,
    /// `swap-window -d -t -N` (negative) or `-t +N` (positive).
    SwapWindow(i32),
    /// `select-layout name`.
    SelectLayout(Layout),
    /// `next-layout`.
    NextLayout,
    /// `previous-layout`.
    PreviousLayout,
    /// `select-layout -E`: spreads out the cells around the active pane.
    SpreadOut,
    /// `rename-window name` (the name is format-expanded as tmux does).
    RenameWindow(String),
    /// `rename-session name`.
    RenameSession(String),
    /// `send-prefix`.
    SendPrefix,
    /// `copy-mode`, or `copy-mode -u` (`page_up`): the active pane enters
    /// copy mode unless it is in it, and with `-u` goes up a page.
    CopyMode { page_up: bool },
    /// `paste-buffer`, `-p` when `bracket`: the newest automatic buffer to
    /// the active pane, line feeds as carriage returns.
    PasteBuffer { bracket: bool },
    /// `delete-buffer`: the newest automatic buffer.
    DeleteBuffer,
}

/// The command as tmux's list-keys shows it.
impl fmt::Display for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const CWD: &str = " -c \"#{pane_current_path}\"";
        let flag = |dir: Direction| match dir {
            Direction::Left => "-L",
            Direction::Right => "-R",
            Direction::Up => "-U",
            Direction::Down => "-D",
        };
        let opt = |on: bool, text: &'static str| if on { text } else { "" };
        match self {
            Command::SplitWindow { horizontal, before, full, cwd_of_active } => {
                let side = if *horizontal { 'h' } else { 'v' };
                write!(f, "split-window -{}{}{side}{}", opt(*before, "b"), opt(*full, "f"), opt(*cwd_of_active, CWD))
            }
            Command::NewWindow { cwd_of_active, at } => {
                let at = match at {
                    NewAt::Free => "",
                    NewAt::AfterCurrent => " -a",
                    NewAt::AfterLast => " -a -t :{end}",
                };
                write!(f, "new-window{at}{}", opt(*cwd_of_active, CWD))
            }
            Command::SelectPane(dir) => write!(f, "select-pane {}", flag(*dir)),
            Command::LastPane => f.write_str("last-pane"),
            Command::NextPane => f.write_str("select-pane -t :.+"),
            Command::ResizePane(dir, 1) => write!(f, "resize-pane {}", flag(*dir)),
            Command::ResizePane(dir, cells) => write!(f, "resize-pane {} {cells}", flag(*dir)),
            Command::ZoomPane => f.write_str("resize-pane -Z"),
            Command::KillPane => f.write_str("kill-pane"),
            Command::KillWindow => f.write_str("kill-window"),
            Command::BreakPane => f.write_str("break-pane"),
            Command::SwapPane { up } => write!(f, "swap-pane {}", if *up { "-U" } else { "-D" }),
            Command::RotateWindow { down } => write!(f, "rotate-window{}", opt(*down, " -D")),
            Command::SelectWindow(index) => write!(f, "select-window -t :={index}"),
            Command::NextWindow => f.write_str("next-window"),
            Command::PreviousWindow => f.write_str("previous-window"),
            Command::LastWindow => f.write_str("last-window"),
            Command::SwapWindow(offset) => write!(f, "swap-window -d -t {offset:+}"),
            Command::SelectLayout(layout) => write!(f, "select-layout {}", layout.name()),
            Command::NextLayout => f.write_str("next-layout"),
            Command::PreviousLayout => f.write_str("previous-layout"),
            Command::SpreadOut => f.write_str("select-layout -E"),
            Command::RenameWindow(name) => write!(f, "rename-window -- {name:?}"),
            Command::RenameSession(name) => write!(f, "rename-session -- {name:?}"),
            Command::SendPrefix => f.write_str("send-prefix"),
            Command::CopyMode { page_up } => write!(f, "copy-mode{}", opt(*page_up, " -u")),
            Command::PasteBuffer { bracket } => write!(f, "paste-buffer{}", opt(*bracket, " -p")),
            Command::DeleteBuffer => f.write_str("delete-buffer"),
        }
    }
}

/// Result of [`Session::command`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandOutput {
    pub effects: Vec<Effect>,
    /// tmux's error message, if the command failed.
    pub error: Option<String>,
}

/// A pane as `list-panes` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneInfo {
    pub pane: PaneId,
    /// The pane's last laid-out position; hidden panes of a zoomed window
    /// keep the one they had before the zoom, as in tmux.
    pub rect: Rect,
    pub active: bool,
    pub title: String,
}

/// A window as `list-windows` reports it, with its panes in index order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowInfo {
    pub index: u32,
    /// tmux `@N`, which stays with the window when its index or its
    /// session changes.
    pub id: u32,
    pub name: String,
    /// The name was set with rename-window, which turns automatic-rename off.
    pub renamed: bool,
    /// The session's current window (`*`).
    pub active: bool,
    /// The previously current window (`-`).
    pub last: bool,
    pub zoomed: bool,
    pub panes: Vec<PaneInfo>,
}

/// One tmux session shown in one GUI window, which is its client.
pub struct Session {
    server: Server,
    /// tmux `$N`.
    id: u32,
    name: String,
    /// Winlinks by index; a winlink is identified by its index.
    winlinks: BTreeMap<u32, Window>,
    curw: u32,
    /// `s->lastw`, most recent first.
    lastw: Vec<u32>,
    keys: KeyState,
    prompt: Option<Prompt>,
    message: Option<(String, Instant)>,
    generation: u64,
    /// No windows are left.
    dead: bool,
    /// The active pane when the session died.
    last_active: PaneId,
    /// The [`Effect::Spawn`] of each pane the running operation created.
    spawned: Vec<Effect>,
    /// Write effects of the running operation.
    writes: Vec<Effect>,
}

impl Session {
    /// new-session: a session of `server` with one window and one pane,
    /// asked for from pane `parent` (whose directory and font size the
    /// first pane takes) or from outside. Returns the first pane's `Spawn`
    /// effect.
    pub fn new(server: &Server, parent: Option<PaneId>) -> (Session, Vec<Effect>) {
        session::new_session(server, parent)
    }

    /// A session with a window for each of `tabs`, as a saved layout has
    /// them: split trees whose leaves stand for the panes to make (their
    /// numbers do not matter). The first window is current and the first
    /// pane of each window active. Returns the new panes' `Spawn` effects,
    /// from outside, and the panes in the trees' order.
    pub fn restore(server: &Server, tabs: &[Node]) -> (Session, Vec<Effect>, Vec<PaneId>) {
        session::restore(server, tabs)
    }

    /// move-window -s @`id` -t `dst`: the window, its panes as they are,
    /// leaves this session for `dst`, where it goes at `position` among the
    /// windows in index order (`-b` before the window there, or `-a` after
    /// the last one) and becomes the current window. A dead `dst` takes
    /// nothing. Returns this session's effects: `Exit` when the window was
    /// its last, since tmux destroys an empty session.
    pub fn move_window(&mut self, id: u32, dst: &mut Session, position: usize) -> Vec<Effect> {
        let Some(idx) = self.window_by_id(id).filter(|_| !dst.dead) else { return Vec::new() };
        let moved = self.winlinks[&idx].panes.iter().map(|p| p.id).collect();
        let mut window = None;
        let effects = self.op_keeping(&moved, |s| window = Some(s.unlink_window(idx)));
        let window = window.expect("unlinked window");
        dst.op(|d| d.link_window(window, position));
        effects
    }

    /// new-session followed by move-window -s @`id`: a new session of the
    /// same server whose only window is this session's window `id`.
    /// Returns it with this session's effects, or `None` without the window.
    pub fn move_window_new(&mut self, id: u32) -> Option<(Session, Vec<Effect>)> {
        self.window_by_id(id)?;
        let mut dst = session::blank(&self.server);
        let effects = self.move_window(id, &mut dst, 0);
        Some((dst, effects))
    }

    /// kill-session: every window and pane goes, then the session.
    pub fn kill(&mut self) -> Vec<Effect> {
        self.op(|s| {
            s.winlinks.clear();
            s.lastw.clear();
            s.dead = true;
        })
    }

    /// The split tree of the window at `index`, with its zoomed pane (GTK
    /// then shows only that pane) and its active pane.
    pub fn tree(&self, index: u32) -> Option<(&Node, Option<PaneId>, PaneId)> {
        let w = self.winlinks.get(&index)?;
        Some((&w.tree, w.zoomed.then_some(w.active), w.active))
    }

    /// GTK allocated the split tree of the window at `index`: its size, the
    /// grid it holds in the active pane's cells (tmux's window size, which
    /// the layouts divide), and for each pane the rectangle and the grid it
    /// holds (tmux's directional selection and formats read them).
    pub fn set_geometry(&mut self, index: u32, area: Rect, grid: (u16, u16), panes: &[(PaneId, Rect, u16, u16)]) {
        let Some(w) = self.winlinks.get_mut(&index) else { return };
        w.area = area;
        w.size = (u32::from(grid.0), u32::from(grid.1));
        for &(wp, rect, cols, rows) in panes {
            if let Some(p) = w.pane_mut_opt(wp) {
                (p.rect, p.cols, p.rows) = (rect, cols, rows);
            }
        }
    }

    /// ghostty's resize_split after a `ResizeSplit` effect: `delta` is the
    /// move as a share of the tree's extent (pixels over the tree's width or
    /// height, the sign of the effect's cells).
    pub fn resize_split(&mut self, pane: PaneId, horizontal: bool, delta: f64) -> Vec<Effect> {
        self.op(|s| {
            if let Some(idx) = s.window_of(pane) {
                s.winlinks.get_mut(&idx).expect("window").resize_split(pane, horizontal, delta);
            }
        })
    }

    /// A split widget writes its ratio back (ghostty's setTreeRatio after a
    /// drag or a clamp): the tree keeps it as f16. The widgets stay, so the
    /// generation does not change.
    pub fn set_ratio(&mut self, index: u32, split: usize, ratio: f64) {
        if let Some(s) = self.winlinks.get_mut(&index).and_then(|w| w.tree.split_at(split)) {
            s.ratio = f16(ratio);
        }
    }

    /// A pane got the keyboard focus (a click on it).
    pub fn focus_pane(&mut self, pane: PaneId) -> Vec<Effect> {
        self.op(|s| s.focus(pane))
    }

    /// Drops pane `source` on the `dir` side of pane `target` (ghostty's
    /// drag and drop of a split).
    pub fn move_pane(&mut self, source: PaneId, target: PaneId, dir: Direction) -> Vec<Effect> {
        self.op(|s| s.drop_pane(source, target, dir))
    }

    /// Answers the prompt [`Session::overlay`] shows, from a dialog: `Some`
    /// confirms or accepts the text, `None` cancels.
    pub fn answer(&mut self, reply: Option<&str>, now: Instant) -> Vec<Effect> {
        self.op(|s| s.prompt_answer(reply, now))
    }

    /// The current window's index (the selected tab).
    pub fn current(&self) -> u32 {
        self.curw
    }

    /// Offers a key to the key tables (prefix, repeat, prompts, copy mode).
    pub fn key(&mut self, key: Key, now: Instant) -> KeyResult {
        self.handle_key(key, now, false)
    }

    /// An automatic repeat of `key`, held down since its last press.
    pub fn key_repeat(&mut self, key: Key, now: Instant) -> KeyResult {
        self.handle_key(key, now, true)
    }

    /// Runs what the prefix table binds `key` to, as the prefix and then
    /// `key` would, but without the repeat time of a `-r` binding: the
    /// binding was picked from a list, such as the GUI's command palette.
    pub fn run_prefix_binding(&mut self, key: Key, now: Instant) -> Vec<Effect> {
        self.run_binding(key, now)
    }

    /// The wheel over `pane` in copy mode, tmux's WheelUpPane and
    /// WheelDownPane in the copy-mode tables: the pane is selected and its
    /// view scrolls `lines` lines (send -N -X scroll-up or scroll-down),
    /// whatever row the cursor is on. tmux scrolls 5 lines; the GUI gives
    /// the lines the wheel scrolls the terminal by. Nothing outside copy mode.
    pub fn wheel(&mut self, pane: PaneId, up: bool, lines: u32) -> Vec<Effect> {
        if !self.in_mode(pane) {
            return Vec::new();
        }
        let command = if up { CopyCommand::ScrollUp } else { CopyCommand::ScrollDown };
        self.op(|s| {
            s.focus(pane);
            s.writes.push(Effect::CopyCommand { pane, command, count: lines });
        })
    }

    /// Whether the pane is in copy mode.
    pub fn in_mode(&self, pane: PaneId) -> bool {
        self.find_pane(pane).is_some_and(|p| p.mode.is_some())
    }

    /// The GUI carried out an [`Effect::CopyCommand`]: keeps the paste
    /// buffer and the search it made, and ends the mode if it was cancelled.
    pub fn copy_result(&mut self, pane: PaneId, result: CopyResult) {
        match result.copied {
            Some(Copied::New(data)) => self.server.buffers().add(data),
            Some(Copied::Append(data)) => self.server.buffers().append(data),
            None => {}
        }
        if let Some(p) = self.find_pane_mut(pane) {
            if let Some(search) = result.search {
                p.search = Some(search);
            }
            if result.cancel {
                p.mode = None;
            }
        }
        self.generation += 1;
    }

    /// The text of the incremental search prompt the GUI shows changed to
    /// `text`: its command runs with `prefix` before it, `=` for an edit,
    /// `+` and `-` for C-s and C-r.
    pub fn prompt_changed(&mut self, text: &str, prefix: char, now: Instant) -> Vec<Effect> {
        self.op(|s| s.prompt_incremental(text, prefix, now))
    }

    /// When the current timed state (the repeat window of a `-r` binding, or
    /// a message) ends; the GUI calls [`Session::tick`] then.
    pub fn deadline(&self) -> Option<Instant> {
        let repeat = self.keys.repeat_deadline();
        let message = self.message.as_ref().map(|m| m.1);
        match (repeat, message) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Expires timed state whose deadline passed.
    pub fn tick(&mut self, now: Instant) {
        self.keys.expire(now);
        if self.message.as_ref().is_some_and(|m| m.1 <= now) {
            self.message = None;
            self.generation += 1;
        }
    }

    /// The pane's process exited: remove it as tmux does with remain-on-exit off.
    pub fn pane_exited(&mut self, pane: PaneId) -> Vec<Effect> {
        self.op(|s| s.destroy_pane(pane))
    }

    /// kill-window -t @`id`.
    pub fn kill_window_id(&mut self, id: u32) -> Vec<Effect> {
        self.op(|s| {
            if let Some(idx) = s.window_by_id(id) {
                s.kill_window(idx);
            }
        })
    }

    /// rename-window -t @`id`.
    pub fn rename_window_id(&mut self, id: u32, name: &str) {
        self.rename_window(id, name);
        self.generation += 1;
    }

    /// Sets `#{pane_title}` (OSC 0/2; tmux defaults it to the host name).
    pub fn set_pane_title(&mut self, pane: PaneId, title: &str) {
        if let Some(p) = self.find_pane_mut(pane)
            && p.title != title
        {
            p.title = title.to_owned();
            self.generation += 1;
        }
    }

    /// Reports the foreground process name of `pane` for automatic-rename;
    /// it names the window while the pane is the window's active pane.
    /// Ignored for windows renamed by the user.
    pub fn set_auto_name(&mut self, pane: PaneId, name: &str) {
        let name = format::vis(name);
        if let Some(p) = self.find_pane_mut(pane)
            && p.auto_name != name
        {
            p.auto_name = name;
            self.generation += 1;
        }
    }

    /// The pane that receives forwarded keys.
    pub fn active_pane(&self) -> PaneId {
        if self.dead { self.last_active } else { self.cur().active }
    }

    /// Changes whenever anything returned by [`Session::view`] may have changed.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The prompt or message tmux would show on the status line, which the
    /// GUI shows as a dialog or a toast.
    pub fn overlay(&self) -> Option<Overlay> {
        if let Some((text, _)) = &self.message {
            return Some(Overlay::Message(text.clone()));
        }
        let p = self.prompt.as_ref()?;
        let prompt = format::drawn_text(&self.prompt_text(p));
        let text = p.buffer.iter().collect();
        Some(match p.kind {
            prompt::PromptKind::ConfirmKillPane { .. } => Overlay::Confirm { prompt, target: ConfirmTarget::Pane },
            prompt::PromptKind::ConfirmKillWindow { .. } => Overlay::Confirm { prompt, target: ConfirmTarget::Window },
            prompt::PromptKind::CopyJump(_) | prompt::PromptKind::CopyRepeat(_) => Overlay::Keys { prompt, text },
            _ => Overlay::Input { prompt, text, cursor: p.index, kind: p.input_kind() },
        })
    }

    /// Runs a command on the current window and pane. Errors are returned
    /// instead of being shown on the status line.
    pub fn command(&mut self, cmd: &Command) -> CommandOutput {
        let mut error = None;
        let effects = self.op(|s| error = s.exec(cmd).err());
        CommandOutput { effects, error }
    }

    /// The windows in index order, as `list-windows` and `list-panes` report them.
    pub fn windows(&self) -> Vec<WindowInfo> {
        let last = self.lastw.first().copied();
        self.winlinks
            .iter()
            .map(|(&index, w)| WindowInfo {
                index,
                id: w.id,
                name: w.name().to_owned(),
                renamed: w.fixed_name.is_some(),
                active: index == self.curw && !self.dead,
                last: Some(index) == last,
                zoomed: w.zoomed,
                panes: w
                    .panes
                    .iter()
                    .map(|p| PaneInfo {
                        pane: p.id,
                        rect: p.rect,
                        active: p.id == w.active,
                        title: p.title.clone(),
                    })
                    .collect(),
            })
            .collect()
    }
}
