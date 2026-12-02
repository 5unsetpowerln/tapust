//! Key tables and the prefix/repeat state machine, ported from tmux 3.6
//! `server_client_handle_key` and `server_client_key_callback`
//! (server-client.c), with the default bindings of `key_bindings_init`
//! (key-bindings.c) overlaid by tmux-pain-control. A pane in copy mode
//! takes keys with its mode's table (copy.rs) instead of the root table.

use std::time::{Duration, Instant};

use crate::copy::{self, ModeAction};
use crate::prompt::PromptKind;
use crate::{Command, Direction, Effect, Key, KeyCode, KeyResult, Layout, Mods, NewAt, Session};

/// The `repeat-time` option.
pub(crate) const REPEAT_TIME: Duration = Duration::from_millis(500);
/// The `display-time` option.
pub(crate) const DISPLAY_TIME: Duration = Duration::from_millis(750);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Table {
    #[default]
    Root,
    Prefix,
    /// The active pane's mode table (`copy-mode` or `copy-mode-vi`), used
    /// instead of the root table; never the client's table.
    Mode,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct KeyState {
    pub table: Table,
    /// `CLIENT_REPEAT`, with the expiry of the repeat timer.
    pub repeat: Option<Instant>,
    /// The key whose press ran this prefix table binding, while the GUI
    /// reports the key's automatic repeats (it is held down).
    pub held: Option<(Key, Binding)>,
}

impl KeyState {
    pub(crate) fn repeat_deadline(&self) -> Option<Instant> {
        self.repeat
    }

    /// server_client_repeat_timer
    pub(crate) fn expire(&mut self, now: Instant) {
        if self.repeat.is_some_and(|deadline| deadline <= now) {
            self.repeat = None;
            self.table = Table::Root;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Run(Command),
    /// `command-prompt -I "#W" { rename-window "%%" }` or the session variant.
    RenamePrompt { session: bool },
    /// `confirm-before -p "kill-pane #P? (y/n)" kill-pane` or the window variant.
    ConfirmKill { window: bool },
    /// `next-window -a` / `previous-window -a`; no window has an alert in
    /// this model, so they fail as tmux does then.
    AlertWindow { next: bool },
    /// A binding of the copy-mode tables.
    Mode(ModeAction),
    /// A default binding the model does not implement: the key is consumed.
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Binding {
    pub repeat: bool,
    pub action: Action,
}

fn bind(repeat: bool, action: Action) -> Option<Binding> {
    Some(Binding { repeat, action })
}

fn run(cmd: Command) -> Option<Binding> {
    bind(false, Action::Run(cmd))
}

fn split(horizontal: bool, full: bool) -> Option<Binding> {
    run(Command::SplitWindow { horizontal, before: false, full, cwd_of_active: true })
}

/// tmux's key_string_lookup_string for the keys the model can tell apart:
/// `None` (no key), `^x` and `C-`, `M-` and `S-` modifiers before a
/// character or a key name, as `set -g prefix` takes them.
pub fn parse_key(string: &str) -> Result<Option<Key>, String> {
    let bad = || format!("bad key: {string}");
    if string.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    let mut mods = Mods::default();
    let mut rest = string;
    if let Some(short) = rest.strip_prefix('^').filter(|r| !r.is_empty()) {
        mods.ctrl = true;
        rest = short;
        // `^A` alone is C-a, as tmux lowercases it.
        let mut chars = rest.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            return Ok(Some(Key { code: KeyCode::Char(c.to_ascii_lowercase()), mods }));
        }
    }
    while let [m, b'-', _, ..] = rest.as_bytes() {
        match m {
            b'C' | b'c' => mods.ctrl = true,
            b'M' | b'm' => mods.meta = true,
            b'S' | b's' => mods.shift = true,
            _ => return Err(bad()),
        }
        rest = &rest[2..];
    }
    let mut chars = rest.chars();
    let code = match (chars.next(), chars.next()) {
        (Some(c), None) if !c.is_control() => KeyCode::Char(c),
        (Some(_), None) | (None, _) => return Err(bad()),
        _ => match rest.to_ascii_lowercase().as_str() {
            "enter" => KeyCode::Enter,
            "escape" => KeyCode::Escape,
            "tab" => KeyCode::Tab,
            "btab" => {
                mods.shift = true;
                KeyCode::Tab
            }
            "bspace" => KeyCode::Backspace,
            "space" => KeyCode::Char(' '),
            "up" => KeyCode::Up,
            "down" => KeyCode::Down,
            "left" => KeyCode::Left,
            "right" => KeyCode::Right,
            "home" => KeyCode::Home,
            "end" => KeyCode::End,
            "ppage" | "pageup" | "pgup" => KeyCode::PageUp,
            "npage" | "pagedown" | "pgdn" => KeyCode::PageDown,
            "ic" | "insert" => KeyCode::Insert,
            "dc" | "delete" => KeyCode::Delete,
            name => match name.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
                Some(n @ 1..=12) => KeyCode::F(n),
                _ => return Err(bad()),
            },
        },
    };
    Ok(Some(Key { code, mods }))
}

/// The command the prefix table binds `key` to, as tmux's list-keys shows
/// it; `None` when `key` is unbound or bound to what the model does not do.
pub fn prefix_command(key: Key) -> Option<String> {
    Some(match prefix_binding(key)?.action {
        Action::Run(cmd) => cmd.to_string(),
        Action::RenamePrompt { session: true } => r##"command-prompt -I "#S" { rename-session -- "%%" }"##.to_owned(),
        Action::RenamePrompt { session: false } => r##"command-prompt -I "#W" { rename-window -- "%%" }"##.to_owned(),
        Action::ConfirmKill { window: true } => r##"confirm-before -p "kill-window #W? (y/n)" kill-window"##.to_owned(),
        Action::ConfirmKill { window: false } => r##"confirm-before -p "kill-pane #P? (y/n)" kill-pane"##.to_owned(),
        Action::AlertWindow { next } => format!("{}-window -a", if next { "next" } else { "previous" }),
        Action::Mode(_) | Action::Unsupported => return None,
    })
}

/// The prefix table: tmux 3.6 defaults with tmux-pain-control on top.
pub(crate) fn prefix_binding(key: Key) -> Option<Binding> {
    use Action::Unsupported;
    use Direction::{Down, Left, Right, Up};
    let m = key.mods;
    match key.code {
        KeyCode::Char(c) if !m.ctrl && !m.meta => match c {
            '!' => run(Command::BreakPane),
            '"' | '-' => split(false, false),
            '%' | '|' => split(true, false),
            '\\' => split(true, true),
            '_' => split(false, true),
            '$' => bind(false, Action::RenamePrompt { session: true }),
            ',' => bind(false, Action::RenamePrompt { session: false }),
            '&' => bind(false, Action::ConfirmKill { window: true }),
            'x' => bind(false, Action::ConfirmKill { window: false }),
            '0'..='9' => run(Command::SelectWindow(c as u32 - '0' as u32)),
            ';' => run(Command::LastPane),
            '<' => bind(true, Action::Run(Command::SwapWindow(-1))),
            '>' => bind(true, Action::Run(Command::SwapWindow(1))),
            'E' => run(Command::SpreadOut),
            'H' => bind(true, Action::Run(Command::ResizePane(Left, 5))),
            'J' => bind(true, Action::Run(Command::ResizePane(Down, 5))),
            'K' => bind(true, Action::Run(Command::ResizePane(Up, 5))),
            'L' => bind(true, Action::Run(Command::ResizePane(Right, 5))),
            'c' => run(Command::NewWindow { cwd_of_active: true, at: NewAt::Free }),
            'h' => run(Command::SelectPane(Left)),
            'j' => run(Command::SelectPane(Down)),
            'k' => run(Command::SelectPane(Up)),
            'l' => run(Command::SelectPane(Right)),
            'n' => run(Command::NextWindow),
            'o' => run(Command::NextPane),
            'p' => run(Command::PreviousWindow),
            'z' => run(Command::ZoomPane),
            '{' => run(Command::SwapPane { up: true }),
            '}' => run(Command::SwapPane { up: false }),
            '[' => run(Command::CopyMode { page_up: false }),
            ']' => run(Command::PasteBuffer { bracket: true }),
            ' ' => run(Command::NextLayout),
            '#' | '\'' | '(' | ')' | '.' | '/' | ':' | '=' | '?' | 'C' | 'D' | 'M' | 'd' | 'f' | 'i'
            | 'm' | 'q' | 'r' | 's' | 't' | 'w' | '~' => bind(false, Unsupported),
            _ => None,
        },
        KeyCode::Char(c) if m.ctrl && !m.meta => match c {
            'b' => run(Command::SendPrefix),
            'o' => run(Command::RotateWindow { down: false }),
            'h' => run(Command::SelectPane(Left)),
            'j' => run(Command::SelectPane(Down)),
            'k' => run(Command::SelectPane(Up)),
            'l' => run(Command::SelectPane(Right)),
            'z' => bind(false, Unsupported),
            _ => None,
        },
        KeyCode::Char(c) if m.meta && !m.ctrl => match c {
            '1' => run(Command::SelectLayout(Layout::EvenHorizontal)),
            '2' => run(Command::SelectLayout(Layout::EvenVertical)),
            '3' => run(Command::SelectLayout(Layout::MainHorizontal)),
            '4' => run(Command::SelectLayout(Layout::MainVertical)),
            '5' => run(Command::SelectLayout(Layout::Tiled)),
            '6' => run(Command::SelectLayout(Layout::MainHorizontalMirrored)),
            '7' => run(Command::SelectLayout(Layout::MainVerticalMirrored)),
            'n' => bind(false, Action::AlertWindow { next: true }),
            'p' => bind(false, Action::AlertWindow { next: false }),
            'o' => run(Command::RotateWindow { down: true }),
            _ => None,
        },
        KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right => {
            let dir = match key.code {
                KeyCode::Up => Up,
                KeyCode::Down => Down,
                KeyCode::Left => Left,
                _ => Right,
            };
            match (m.ctrl, m.meta, m.shift) {
                (false, false, false) => bind(true, Action::Run(Command::SelectPane(dir))),
                (false, true, false) => bind(true, Action::Run(Command::ResizePane(dir, 5))),
                (true, false, false) => bind(true, Action::Run(Command::ResizePane(dir, 1))),
                (false, false, true) => bind(true, Unsupported),
                _ => None,
            }
        }
        KeyCode::Delete if m == Default::default() => bind(true, Unsupported),
        KeyCode::PageUp if m == Default::default() => run(Command::CopyMode { page_up: true }),
        _ => None,
    }
}

impl Session {
    /// Whether keys go to a key table other than the root: the prefix was
    /// pressed, or a `-r` binding may repeat. They are commands then, not
    /// text for the pane.
    pub fn awaits_binding(&self) -> bool {
        self.keys.table != Table::Root
    }

    /// server_client_handle_key followed by server_client_key_callback;
    /// `repeat` is an automatic repeat of a key held down. A key held after
    /// it ran a prefix binding runs a `-r` binding again for as long as it is
    /// held, whatever the repeat time, and its repeats do nothing after any
    /// other binding: tmux cannot tell them from presses, which type into
    /// the pane once the repeat time is over.
    pub(crate) fn handle_key(&mut self, key: Key, now: Instant, repeat: bool) -> KeyResult {
        self.tick(now);
        if self.dead {
            return KeyResult::Handled(Vec::new());
        }
        if self.message.take().is_some() {
            self.generation += 1;
        }
        match self.keys.held.clone() {
            Some((held, binding)) if repeat && held == key => {
                if !binding.repeat {
                    return KeyResult::Handled(Vec::new());
                }
                self.keys.table = Table::Prefix;
                self.keys.repeat = Some(now + REPEAT_TIME);
                return KeyResult::Handled(self.op(|s| s.dispatch(binding.action, now)));
            }
            _ => self.keys.held = None,
        }
        let mut effects = Vec::new();
        if self.prompt.is_some() {
            let mut goes_on = false;
            effects = self.op(|s| goes_on = s.prompt_key(key, now));
            if !goes_on {
                return KeyResult::Handled(effects);
            }
        }
        match self.key_callback(key, now) {
            KeyResult::Handled(more) => {
                effects.extend(more);
                KeyResult::Handled(effects)
            }
            // A numeric prompt's answer only sets the mode's prefix.
            forward => forward,
        }
    }

    /// server_client_key_callback
    fn key_callback(&mut self, key: Key, now: Instant) -> KeyResult {
        let in_mode = self.cur().pane(self.cur().active).mode.is_some();
        let mut table = match self.keys.table {
            Table::Root if in_mode => Table::Mode,
            table => table,
        };
        let mut first = table;
        loop {
            if self.server.prefix() == Some(key) && table != Table::Prefix {
                self.keys.table = Table::Prefix;
                return KeyResult::Handled(Vec::new());
            }
            let repeating = self.keys.repeat.is_some();

            let binding = match table {
                Table::Prefix => prefix_binding(key),
                Table::Mode => copy::binding(key, self.server.mode_keys(), self.server.copy_action())
                    .map(|action| Binding { repeat: false, action: Action::Mode(action) }),
                Table::Root => None,
            };
            if let Some(binding) = binding {
                if repeating && !binding.repeat {
                    self.keys.table = Table::Root;
                    table = Table::Root;
                    first = Table::Root;
                    self.keys.repeat = None;
                    continue;
                }
                if table == Table::Prefix {
                    self.keys.held = Some((key, binding.clone()));
                }
                if binding.repeat {
                    self.keys.repeat = Some(now + REPEAT_TIME);
                } else {
                    self.keys.repeat = None;
                    self.keys.table = Table::Root;
                }
                return KeyResult::Handled(self.op(|s| s.dispatch(binding.action, now)));
            }

            if table != Table::Root || repeating {
                self.keys.table = Table::Root;
                table = Table::Root;
                if repeating {
                    first = table;
                }
                self.keys.repeat = None;
                continue;
            }
            if first != table && !repeating {
                self.keys.table = Table::Root;
                return KeyResult::Handled(Vec::new());
            }
            return KeyResult::Forward(self.cur().active);
        }
    }

    /// Session::run_prefix_binding: the binding runs as from the prefix
    /// table, which leaves the key tables at the root without repeating.
    pub(crate) fn run_binding(&mut self, key: Key, now: Instant) -> Vec<Effect> {
        self.tick(now);
        let Some(binding) = prefix_binding(key) else { return Vec::new() };
        self.keys = KeyState::default();
        self.op(|s| s.dispatch(binding.action, now))
    }

    fn dispatch(&mut self, action: Action, now: Instant) {
        let result = match action {
            Action::Run(cmd) => self.exec(&cmd),
            Action::RenamePrompt { session: true } => {
                self.open_prompt(PromptKind::RenameSession, now);
                Ok(())
            }
            Action::RenamePrompt { session: false } => {
                let window = self.cur().id;
                self.open_prompt(PromptKind::RenameWindow { window }, now);
                Ok(())
            }
            Action::ConfirmKill { window: true } => {
                let window = self.cur().id;
                self.open_prompt(PromptKind::ConfirmKillWindow { window }, now);
                Ok(())
            }
            Action::ConfirmKill { window: false } => {
                let pane = self.cur().active;
                self.open_prompt(PromptKind::ConfirmKillPane { pane }, now);
                Ok(())
            }
            Action::Mode(ModeAction::Send(command)) => self.send_copy(command),
            Action::Mode(ModeAction::Prompt(kind)) => {
                self.open_prompt(kind, now);
                Ok(())
            }
            Action::AlertWindow { next: true } => Err("no next window".to_owned()),
            Action::AlertWindow { next: false } => Err("no previous window".to_owned()),
            Action::Unsupported => Ok(()),
        };
        if let Err(error) = result {
            self.show_error(&error, now);
        }
    }

    /// cmdq_error for a command run by an attached client: the message is
    /// shown for display-time with its first letter capitalised.
    pub(crate) fn show_error(&mut self, error: &str, now: Instant) {
        let mut chars = error.chars();
        let text = match chars.next() {
            Some(c) => c.to_ascii_uppercase().to_string() + chars.as_str(),
            None => String::new(),
        };
        self.message = Some((text, now + DISPLAY_TIME));
    }
}
