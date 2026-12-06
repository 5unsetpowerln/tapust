//! The configuration file, `config.toml`, `.yaml`, `.yml`, `.json` or
//! `.jsonc` in `$XDG_CONFIG_HOME/tapust`: tables of settings such as
//! `[font]`, `[window]` and `[tmux]`, whose values take the forms of
//! ghostty's options where ghostty has them and tapust's for the others.
//! A setting that cannot be applied is a diagnostic naming it
//! (`font.size`) and leaves its option as it was; the other settings
//! still apply. The colors are not set here: they come from the theme
//! file that `theme` names (see scheme).

use std::collections::HashSet;
#[cfg(unix)]
use std::ffi::CStr;
use std::fmt;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use mux::{CopyAction, Key, ModeKeys};
use serde_json::Value;
use term::{CursorShape, Palette};

use crate::bindings::{Keybinds, MAX_POINTS, MIN_POINTS};
use crate::scheme::{self, EXTENSIONS, Scheme};
use crate::{theme, themes};

/// ghostty's Command: a command line for `/bin/sh -c`, or with `direct:`
/// words run as they are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Shell(String),
    Direct(Vec<String>),
}

/// tapust's `profile`: a named program that a new pane can start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub name: String,
    pub command: Command,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkingDirectory {
    /// The directory tapust was started in.
    Inherit,
    Home,
    Path(PathBuf),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyOnSelect {
    None,
    Primary,
    Clipboard,
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmClose {
    False,
    True,
    Always,
}

/// ghostty's Theme: the theme for a light and for a dark desktop, the same
/// one unless `light:` and `dark:` name two.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Theme {
    pub light: String,
    pub dark: String,
}

impl Theme {
    /// The theme follows the desktop's light or dark style.
    pub fn conditional(&self) -> bool {
        self.light != self.dark
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowTheme {
    /// A light and dark theme pair takes its light side.
    Auto,
    Light,
    Dark,
    /// As auto.
    Ghostty,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShowTabBar {
    Always,
    /// With two tabs or more.
    Auto,
    Never,
}

/// Which edge of the window the tab bar is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabBarPosition {
    Top,
    Bottom,
}

/// ghostty's window-decoration without `server`: the compositor's
/// decorations where it draws them, else the ones winit draws; none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decoration {
    Auto,
    Client,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subtitle {
    False,
    WorkingDirectory,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewTabPosition {
    /// After the current tab.
    Current,
    End,
}

/// ghostty's window-padding-balance: leftover space split around the grid,
/// with `true` keeping the top padding near the side padding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaddingBalance {
    False,
    True,
    Equal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaddingColor {
    Background,
    /// The nearest cell's background, unless ghostty's heuristics say no.
    Extend,
    ExtendAlways,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// `font-family`: one family, as tapust has no fallback families.
    pub font_family: Option<String>,
    pub font_size: f32,
    /// The colors, from the theme file `theme` names.
    pub scheme: Scheme,
    pub cursor_style: CursorShape,
    pub cursor_style_blink: Option<bool>,
    /// The theme file the colors are read from, if any.
    pub theme: Option<Theme>,
    pub window_theme: WindowTheme,
    pub background_opacity: f64,
    pub background_opacity_cells: bool,
    pub unfocused_split_opacity: f64,
    pub window_show_tab_bar: ShowTabBar,
    /// `tab-bar-position`, tapust's.
    pub tab_bar_position: TabBarPosition,
    pub window_decoration: Decoration,
    pub window_subtitle: Subtitle,
    pub window_new_tab_position: NewTabPosition,
    /// The initial grid of a new window, in cells; 0 leaves the size to GTK.
    pub window_width: u32,
    pub window_height: u32,
    /// `window-padding-x` (left, right) and `window-padding-y` (top,
    /// bottom), in points.
    pub window_padding_x: (u32, u32),
    pub window_padding_y: (u32, u32),
    pub window_padding_balance: PaddingBalance,
    pub window_padding_color: PaddingColor,
    /// `command`: unset, the login shell as a login shell.
    pub command: Option<Command>,
    /// `profile = NAME = COMMAND`, tapust's, repeatable: the programs a new
    /// pane chooses from, in this order; COMMAND is read as `command`.
    pub profiles: Vec<Profile>,
    /// `default-profile`, tapust's: the profile chosen until another is.
    pub default_profile: Option<String>,
    /// `split-inherit-profile`, tapust's: a split starts the profile of the
    /// pane it splits instead of asking for one.
    pub split_inherit_profile: bool,
    pub working_directory: WorkingDirectory,
    pub copy_on_select: CopyOnSelect,
    pub confirm_close_surface: ConfirmClose,
    pub keybind: Keybinds,
    /// `scrollback-lines`, tapust's: ghostty's scrollback-limit counts bytes.
    pub scrollback_lines: usize,
    /// `tmux-prefix`, tmux's `prefix`; `None` is no prefix key.
    pub tmux_prefix: Option<Key>,
    /// `tmux-mode-keys`, tmux's `mode-keys`; unset, tmux's rule from
    /// $VISUAL and $EDITOR.
    pub tmux_mode_keys: Option<ModeKeys>,
    /// `tmux-copy-action`, tapust's: what the copy-mode keys that copy the
    /// selection (Enter and C-j with vi keys, C-w and M-w with emacs keys)
    /// send; tmux's tables send copy-pipe-and-cancel.
    pub tmux_copy_action: CopyAction,
    /// `split-resize-transition`, tapust's: how long a divider takes to move
    /// to a ratio a key gave (resize-pane, a layout); zero moves it at once.
    pub split_resize_transition: Duration,
    /// `split-resize-step`, tapust's: the logical pixels a resize by key of
    /// five cells (pain-control's step) moves a divider, in either
    /// direction; unset, five cell widths.
    pub split_resize_step: Option<f64>,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            font_family: None,
            font_size: theme::FONT_POINTS,
            scheme: Scheme::default(),
            cursor_style: CursorShape::Block,
            cursor_style_blink: None,
            theme: None,
            window_theme: WindowTheme::Auto,
            background_opacity: 1.0,
            background_opacity_cells: false,
            unfocused_split_opacity: 0.7,
            window_show_tab_bar: ShowTabBar::Auto,
            tab_bar_position: TabBarPosition::Top,
            window_decoration: Decoration::Auto,
            window_subtitle: Subtitle::False,
            window_new_tab_position: NewTabPosition::Current,
            window_width: 0,
            window_height: 0,
            window_padding_x: (2, 2),
            window_padding_y: (2, 2),
            window_padding_balance: PaddingBalance::False,
            window_padding_color: PaddingColor::Background,
            command: None,
            profiles: Vec::new(),
            default_profile: None,
            split_inherit_profile: false,
            // Windows Terminal starts its profiles in %USERPROFILE%; a
            // program started from the Start menu has no directory of the
            // user's to inherit.
            working_directory: if cfg!(windows) { WorkingDirectory::Home } else { WorkingDirectory::Inherit },
            copy_on_select: CopyOnSelect::Primary,
            confirm_close_surface: ConfirmClose::True,
            keybind: Keybinds::default(),
            scrollback_lines: 10_000,
            tmux_prefix: Some(mux::DEFAULT_PREFIX),
            tmux_mode_keys: None,
            tmux_copy_action: CopyAction::CopyPipeAndCancel,
            split_resize_transition: Duration::ZERO,
            split_resize_step: None,
        }
    }
}

impl Config {
    pub fn font_family(&self) -> &str {
        self.font_family.as_deref().unwrap_or(theme::FONT_FAMILY)
    }

    /// The terminal's configured colors; a cursor color of the cell's own
    /// colors is drawn, not a color of the terminal.
    pub fn term_palette(&self) -> Palette {
        let s = &self.scheme;
        let cursor = match s.cursor {
            Some(scheme::TerminalColor::Rgb(c)) => Some(c),
            _ => None,
        };
        Palette { indexed: s.palette, foreground: s.foreground, background: s.background, cursor }
    }
}

/// A line that could not be applied, or a file that could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    /// The file and the line in it, where the error's reader knows it.
    pub location: Option<(PathBuf, Option<usize>)>,
    /// The column at the line, which a file's syntax errors know.
    pub column: Option<usize>,
    /// The setting, as the file names it (`font.size`).
    pub key: String,
    pub message: String,
}

/// ghostty's Diagnostic.format: `path:line:key: message`, or
/// `path: key: message` without the line.
impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some((path, line)) = &self.location {
            write!(f, "{}:", path.display())?;
            match line {
                Some(line) => {
                    write!(f, "{line}:")?;
                    if let Some(column) = self.column {
                        write!(f, "{column}:")?;
                    }
                }
                None => f.write_str(" ")?,
            }
        }
        if !self.key.is_empty() {
            write!(f, "{}: ", self.key)?;
        } else if matches!(self.location, Some((_, Some(_)))) {
            f.write_str(" ")?;
        }
        f.write_str(&self.message)
    }
}

/// The configuration directory: `$XDG_CONFIG_HOME/tapust`, with
/// `~/.config` for an unset or empty XDG_CONFIG_HOME (`%APPDATA%` on
/// Windows).
pub fn dir() -> Result<PathBuf, String> {
    match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => Ok(PathBuf::from(dir).join("tapust")),
        None => Ok(config_home()?.join("tapust")),
    }
}

/// The configuration file to open: the one there is, else `config.toml`,
/// to be made.
pub fn path() -> Result<PathBuf, String> {
    let dir = dir()?;
    Ok(find(&dir)?.unwrap_or_else(|| dir.join("config.toml")))
}

/// The configuration file in `dir`: the one `config.<extension>` there
/// is, or none. Two of them, or only ghostty's `config` of old, are
/// errors that read none.
fn find(dir: &Path) -> Result<Option<PathBuf>, String> {
    let found: Vec<PathBuf> = EXTENSIONS.iter().map(|e| dir.join(format!("config.{e}"))).filter(|p| p.is_file()).collect();
    match found.as_slice() {
        [] if dir.join("config").is_file() => Err(format!(
            "{} is no longer read: write the settings in one of config.{} there",
            dir.join("config").display(),
            EXTENSIONS.join(", config.")
        )),
        [] => Ok(None),
        [one] => Ok(Some(one.clone())),
        many => {
            let names: Vec<String> = many.iter().map(|p| p.display().to_string()).collect();
            Err(format!("only one configuration file is read, and there are {}", names.join(" and ")))
        }
    }
}

#[cfg(unix)]
fn config_home() -> Result<PathBuf, String> {
    Ok(home().ok_or("neither XDG_CONFIG_HOME nor a home directory is known")?.join(".config"))
}

#[cfg(windows)]
fn config_home() -> Result<PathBuf, String> {
    let dir = std::env::var_os("APPDATA").filter(|v| !v.is_empty());
    dir.map(PathBuf::from).ok_or_else(|| "neither XDG_CONFIG_HOME nor APPDATA is set".to_owned())
}

/// The user's profile directory (USERPROFILE).
#[cfg(windows)]
pub fn home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").filter(|h| !h.is_empty()).map(PathBuf::from)
}

/// $HOME, else the password database's home directory (ghostty's
/// internal_os.home).
#[cfg(unix)]
pub fn home() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        return Some(PathBuf::from(home));
    }
    let pw = unsafe { libc::getpwuid(libc::getuid()) };
    if pw.is_null() || unsafe { (*pw).pw_dir }.is_null() {
        return None;
    }
    let dir = unsafe { CStr::from_ptr((*pw).pw_dir) };
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(dir.to_bytes())))
}

/// Reads the configuration file, which may be missing, and the files its
/// `config-file` lines name, and the colors of the theme they name (its
/// dark one when `dark`); `font_exists` tells the font families there are.
pub fn load(font_exists: &dyn Fn(&str) -> bool, dark: bool) -> (Config, Vec<Diagnostic>) {
    let mut loader = Loader::new(font_exists);
    match dir() {
        Ok(dir) => {
            match find(&dir) {
                Ok(Some(path)) => loader.load(&path),
                Ok(None) => {}
                Err(message) => loader.error(message),
            }
            loader.load_theme(&dir.join("themes"), dark);
        }
        Err(message) => loader.error(message),
    }
    (loader.config, loader.diagnostics)
}

/// The settings of each table of the file, as the options they set are
/// named in `Loader::set`.
const SETTINGS: &[(&str, &str, &str)] = &[
    ("font", "family", "font-family"),
    ("font", "size", "font-size"),
    ("cursor", "style", "cursor-style"),
    ("cursor", "blink", "cursor-style-blink"),
    ("window", "theme", "window-theme"),
    ("window", "decoration", "window-decoration"),
    ("window", "subtitle", "window-subtitle"),
    ("window", "width", "window-width"),
    ("window", "height", "window-height"),
    ("window", "background-opacity", "background-opacity"),
    ("window", "background-opacity-cells", "background-opacity-cells"),
    ("window", "padding-x", "window-padding-x"),
    ("window", "padding-y", "window-padding-y"),
    ("window", "padding-balance", "window-padding-balance"),
    ("window", "padding-color", "window-padding-color"),
    ("window", "confirm-close", "confirm-close-surface"),
    ("tab-bar", "show", "window-show-tab-bar"),
    ("tab-bar", "position", "tab-bar-position"),
    ("tab-bar", "new-tab-position", "window-new-tab-position"),
    ("terminal", "command", "command"),
    ("terminal", "working-directory", "working-directory"),
    ("terminal", "copy-on-select", "copy-on-select"),
    ("terminal", "scrollback-lines", "scrollback-lines"),
    ("split", "unfocused-opacity", "unfocused-split-opacity"),
    ("split", "resize-step", "split-resize-step"),
    ("split", "resize-transition", "split-resize-transition"),
    ("split", "inherit-profile", "split-inherit-profile"),
    ("tmux", "prefix", "tmux-prefix"),
    ("tmux", "mode-keys", "tmux-mode-keys"),
    ("tmux", "copy-action", "tmux-copy-action"),
    ("profiles", "default", "default-profile"),
];

/// ghostty's color options, which a theme file sets in tapust.
const COLORS: [&str; 9] = [
    "background",
    "foreground",
    "palette",
    "cursor-color",
    "cursor-text",
    "selection-foreground",
    "selection-background",
    "unfocused-split-fill",
    "split-divider-color",
];

/// A scalar setting as `Loader::set` takes it: a string as it is, a
/// number or a boolean as written, nothing (JSON's and YAML's null) as the
/// empty value that resets the option.
fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Null => Some(String::new()),
        Value::Array(_) | Value::Object(_) => None,
    }
}

#[derive(Debug)]
enum Error {
    Unknown,
    Required,
    Invalid,
    /// An invalid value, and why.
    Hint(String),
    Message(String),
}

struct Loader<'a> {
    config: Config,
    diagnostics: Vec<Diagnostic>,
    /// The `config-file` paths, and whether each is optional; the files
    /// from `next_include` on are still to be read.
    includes: Vec<(PathBuf, bool)>,
    next_include: usize,
    font_exists: &'a dyn Fn(&str) -> bool,
    /// The file whose `theme` took effect.
    theme_location: Option<(PathBuf, Option<usize>)>,
}

impl Loader<'_> {
    fn new(font_exists: &dyn Fn(&str) -> bool) -> Loader<'_> {
        let config = Config::default();
        Loader {
            config,
            diagnostics: Vec::new(),
            includes: Vec::new(),
            next_include: 0,
            font_exists,
            theme_location: None,
        }
    }

    /// Reads the colors from the theme file `theme` names (its dark one
    /// when `dark`), found by name in `themes` and then among the bundled
    /// themes.
    fn load_theme(&mut self, themes: &Path, dark: bool) {
        let Some(theme) = self.config.theme.clone() else { return };
        let name = if dark { &theme.dark } else { &theme.light };
        match find_theme(name, themes) {
            Ok((path, extension, text)) => match scheme::parse(extension, &text) {
                Ok(scheme) => self.config.scheme = scheme,
                Err(failure) => self.failure(&path, failure),
            },
            Err(messages) => {
                for message in messages {
                    let location = self.theme_location.clone();
                    self.diagnostics.push(Diagnostic { location, column: None, key: "theme".to_owned(), message });
                }
            }
        }
    }

    fn error(&mut self, message: String) {
        self.diagnostics.push(Diagnostic { location: None, column: None, key: String::new(), message });
    }

    /// A file's syntax error, at its line and column where its reader knows
    /// them.
    fn failure(&mut self, path: &Path, failure: scheme::Failure) {
        self.diagnostics.push(Diagnostic {
            location: Some((path.to_owned(), failure.at.map(|(line, _)| line))),
            column: failure.at.map(|(_, column)| column),
            key: String::new(),
            message: failure.message,
        });
    }

    /// The file at `path`, then the files its `config-file` names, each
    /// after the file that names it was read (ghostty's loadRecursiveFiles),
    /// each once.
    fn load(&mut self, path: &Path) {
        match std::fs::read(path) {
            Ok(bytes) => self.file(path, &bytes),
            Err(err) => self.error(format!("error reading config file {}: {err}", path.display())),
        }
        let mut read = HashSet::new();
        if let Ok(path) = real_path(path) {
            read.insert(path);
        }
        while let Some((include, optional)) = self.includes.get(self.next_include).cloned() {
            self.next_include += 1;
            if !read.insert(include.clone()) {
                self.error(format!("config-file {}: cycle detected", include.display()));
                continue;
            }
            match std::fs::read(&include) {
                Ok(bytes) => self.file(&include, &bytes),
                Err(err) if optional && err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => self.error(format!("error opening config-file {}: {err}", include.display())),
            }
        }
    }

    /// A configuration file of `bytes`, read in the format of its
    /// extension: its tables of settings, and the settings outside them.
    fn file(&mut self, path: &Path, bytes: &[u8]) {
        let extension = path.extension().and_then(|e| e.to_str()).unwrap_or_default();
        let tree: Value = match scheme::read(extension, bytes) {
            Ok(tree) => tree,
            Err(failure) => return self.failure(path, failure),
        };
        let at = (path.to_owned(), None);
        let tree = match tree {
            Value::Object(tree) => tree,
            // YAML's empty file, or one of comments alone.
            Value::Null => return,
            _ => return self.wrong(&at, "", "the file must be a table of settings"),
        };
        let dir = path.parent().unwrap_or(Path::new("/"));
        for (name, value) in &tree {
            match (name.as_str(), value) {
                ("theme", value) => {
                    if self.theme(&at, value) {
                        self.theme_location = Some(at.clone());
                    }
                }
                ("keybind" | "config-file", Value::Array(items)) => {
                    for (i, item) in items.iter().enumerate() {
                        self.setting(&at, &format!("{name}[{i}]"), name, item, dir);
                    }
                }
                ("keybind" | "config-file", Value::Null) => self.setting(&at, name, name, value, dir),
                ("keybind" | "config-file", _) => self.wrong(&at, name, "it must be a list"),
                ("profiles", Value::Object(table)) => {
                    for (key, value) in table {
                        let path = format!("profiles.{key}");
                        match key.as_str() {
                            "list" => self.profiles(&at, value),
                            _ => self.table_setting(&at, "profiles", key, &path, value, dir),
                        }
                    }
                }
                (table, Value::Object(settings)) if SETTINGS.iter().any(|(t, _, _)| *t == table) => {
                    for (key, value) in settings {
                        self.table_setting(&at, table, key, &format!("{table}.{key}"), value, dir);
                    }
                }
                (table, _) if SETTINGS.iter().any(|(t, _, _)| *t == table) => {
                    self.wrong(&at, table, "it must be a table of settings");
                }
                (color, _) if COLORS.contains(&color) => {
                    self.wrong(&at, color, "colors are set in the theme file that theme names");
                }
                (other, _) => self.wrong(&at, other, "unknown field"),
            }
        }
    }

    /// The setting `key` of `table`, by the option it sets.
    fn table_setting(&mut self, at: &(PathBuf, Option<usize>), table: &str, key: &str, path: &str, value: &Value, dir: &Path) {
        match SETTINGS.iter().find(|(t, k, _)| *t == table && *k == key) {
            Some((_, _, option)) => self.setting(at, path, option, value, dir),
            None => self.wrong(at, path, "unknown field"),
        }
    }

    /// The setting the file names `path`, which sets `option`: a scalar,
    /// or for the padding a pair of numbers.
    fn setting(&mut self, at: &(PathBuf, Option<usize>), path: &str, option: &str, value: &Value, dir: &Path) {
        let padding = option.starts_with("window-padding-");
        let text = match value {
            Value::Array(pair) if padding && pair.len() == 2 => {
                pair.iter().map(scalar).collect::<Option<Vec<_>>>().map(|pair| pair.join(","))
            }
            value => scalar(value),
        };
        match text {
            Some(text) => self.apply(at, path, option, &text, dir),
            None if padding => self.wrong(at, path, "it must be a number, or two for both sides"),
            None => self.wrong(at, path, "it must be one value"),
        }
    }

    /// `theme`: one theme, or a light and a dark one; nothing for none.
    /// Returns whether it took effect.
    fn theme(&mut self, at: &(PathBuf, Option<usize>), value: &Value) -> bool {
        let name = |value: Option<&Value>| match value {
            Some(Value::String(name)) if !name.is_empty() => expand_home(name).ok().map(|p| p.to_string_lossy().into_owned()),
            _ => None,
        };
        self.config.theme = match value {
            Value::Null => None,
            Value::String(_) => match name(Some(value)) {
                Some(theme) => Some(Theme { light: theme.clone(), dark: theme }),
                None => {
                    self.wrong(at, "theme", "it must name a theme");
                    return false;
                }
            },
            Value::Object(pair) => match (name(pair.get("light")), name(pair.get("dark"))) {
                (Some(light), Some(dark)) if pair.len() == 2 => Some(Theme { light, dark }),
                _ => {
                    self.wrong(at, "theme", "a theme pair is { light = NAME, dark = NAME }");
                    return false;
                }
            },
            _ => {
                self.wrong(at, "theme", "it must name a theme, or a light and a dark one");
                return false;
            }
        };
        true
    }

    /// `profiles.list`: the profiles, each `{ name, command }`, in their
    /// order; nothing for none.
    fn profiles(&mut self, at: &(PathBuf, Option<usize>), value: &Value) {
        let items = match value {
            Value::Null => return self.config.profiles.clear(),
            Value::Array(items) => items,
            _ => return self.wrong(at, "profiles.list", "it must be a list of { name, command }"),
        };
        let mut profiles: Vec<Profile> = Vec::new();
        for (i, item) in items.iter().enumerate() {
            let path = format!("profiles.list[{i}]");
            let field = |key: &str| item.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
            let fields = item.as_object().is_some_and(|o| o.len() == 2);
            let (Some(name), Some(line), true) = (field("name"), field("command"), fields) else {
                self.wrong(at, &path, "a profile is { name = NAME, command = COMMAND }");
                continue;
            };
            let command = match command(line) {
                Ok(command) => command,
                Err(_) => {
                    self.wrong(at, &format!("{path}.command"), "it must be a command line");
                    continue;
                }
            };
            // A name given again keeps its place with the new command.
            match profiles.iter_mut().find(|p| p.name == name) {
                Some(profile) => profile.command = command,
                None => profiles.push(Profile { name: name.to_owned(), command }),
            }
        }
        self.config.profiles = profiles;
    }

    /// A diagnostic of the setting the file names `path`.
    fn wrong(&mut self, at: &(PathBuf, Option<usize>), path: &str, message: &str) {
        let location = Some(at.clone());
        self.diagnostics.push(Diagnostic { location, column: None, key: path.to_owned(), message: message.to_owned() });
    }

    /// Applies `text` to `option`, or tells why it could not, naming the
    /// setting as the file does (`path`).
    fn apply(&mut self, at: &(PathBuf, Option<usize>), path: &str, option: &str, text: &str, dir: &Path) {
        let Err(err) = self.set(option, Some(text), dir) else { return };
        let values = valid_values(option);
        let message = match err {
            Error::Unknown => "unknown field".to_owned(),
            Error::Required => format!("value required{values}"),
            Error::Invalid => format!("invalid value \"{text}\"{values}"),
            Error::Hint(hint) => format!("invalid value \"{text}\", {hint}"),
            Error::Message(message) => message,
        };
        self.wrong(at, path, &message);
    }

    /// Applies one line; an empty value resets the option to its default
    /// (ghostty's parseIntoField), and a key alone sets a boolean.
    fn set(&mut self, key: &str, value: Option<&str>, dir: &Path) -> Result<(), Error> {
        let default = Config::default();
        let c = &mut self.config;
        match key {
            "font-family" => match required(value)? {
                "" => c.font_family = None,
                family if !(self.font_exists)(family) => {
                    return Err(Error::Hint("no font family has that name".to_owned()));
                }
                family => c.font_family = Some(family.to_owned()),
            },
            "font-size" => c.font_size = or_default(value, default.font_size, font_size)?,
            "cursor-style" => c.cursor_style = or_default(value, default.cursor_style, |v| one_of(v, CURSOR_STYLES))?,
            "cursor-style-blink" => {
                c.cursor_style_blink = match value {
                    None => Some(true),
                    Some("") => None,
                    Some(v) => Some(boolean(v)?),
                }
            }
            "command" => c.command = optional(value, command)?,
            "profile" => match required(value)? {
                "" => c.profiles.clear(),
                entry => {
                    let (name, line) = entry.split_once('=').ok_or(Error::Invalid)?;
                    let name = name.trim();
                    if name.is_empty() {
                        return Err(Error::Invalid);
                    }
                    let command = command(line)?;
                    // A name set again keeps its place with the new command.
                    match c.profiles.iter_mut().find(|p| p.name == name) {
                        Some(profile) => profile.command = command,
                        None => c.profiles.push(Profile { name: name.to_owned(), command }),
                    }
                }
            },
            "default-profile" => c.default_profile = optional(value, |v| Ok(v.to_owned()))?,
            "split-inherit-profile" => c.split_inherit_profile = flag(value, default.split_inherit_profile)?,
            "working-directory" => {
                c.working_directory = or_default(value, default.working_directory, working_directory)?
            }
            "copy-on-select" => {
                // ghostty's compatCopyOnSelect: true is primary on Linux.
                c.copy_on_select = or_default(value, default.copy_on_select, |v| match v {
                    "true" => Ok(CopyOnSelect::Primary),
                    "false" => Ok(CopyOnSelect::None),
                    _ => one_of(v, COPY_ON_SELECT),
                })?
            }
            "confirm-close-surface" => {
                let parse = |v: &str| one_of(v, CONFIRM_CLOSE);
                c.confirm_close_surface = or_default(value, default.confirm_close_surface, parse)?
            }
            "keybind" => match required(value)? {
                "" => c.keybind = default.keybind,
                "clear" => c.keybind.clear(),
                entry => c.keybind.parse(entry).ok_or(Error::Invalid)?,
            },
            "scrollback-lines" => {
                c.scrollback_lines = or_default(value, default.scrollback_lines, |v| {
                    integer(v).map(|lines| lines as usize).ok_or(Error::Invalid)
                })?
            }
            "tmux-prefix" => {
                c.tmux_prefix = or_default(value, default.tmux_prefix, |v| mux::parse_key(v).map_err(Error::Message))?
            }
            "tmux-mode-keys" => c.tmux_mode_keys = optional(value, |v| one_of(v, MODE_KEYS))?,
            "tmux-copy-action" => {
                c.tmux_copy_action = or_default(value, default.tmux_copy_action, |v| one_of(v, COPY_ACTIONS))?;
            }
            "split-resize-step" => c.split_resize_step = optional(value, pixels)?,
            "split-resize-transition" => {
                c.split_resize_transition = or_default(value, default.split_resize_transition, duration)?
            }
            "window-theme" => c.window_theme = or_default(value, default.window_theme, |v| one_of(v, WINDOW_THEMES))?,
            "background-opacity" => {
                c.background_opacity = or_default(value, default.background_opacity, |v| fraction(v, 0.0))?
            }
            "background-opacity-cells" => c.background_opacity_cells = flag(value, default.background_opacity_cells)?,
            "unfocused-split-opacity" => {
                // ghostty's lowest: a split any fainter is hard to make out.
                let parse = |v: &str| fraction(v, 0.15);
                c.unfocused_split_opacity = or_default(value, default.unfocused_split_opacity, parse)?
            }
            "window-show-tab-bar" => {
                c.window_show_tab_bar = or_default(value, default.window_show_tab_bar, |v| one_of(v, SHOW_TAB_BAR))?
            }
            "tab-bar-position" => {
                let parse = |v: &str| one_of(v, TAB_BAR_POSITIONS);
                c.tab_bar_position = or_default(value, default.tab_bar_position, parse)?
            }
            "window-decoration" => {
                c.window_decoration = match value {
                    None => Decoration::Auto,
                    value => or_default(value, default.window_decoration, decoration)?,
                }
            }
            "window-subtitle" => {
                c.window_subtitle = or_default(value, default.window_subtitle, |v| one_of(v, SUBTITLES))?
            }
            "window-new-tab-position" => {
                let parse = |v: &str| one_of(v, NEW_TAB_POSITIONS);
                c.window_new_tab_position = or_default(value, default.window_new_tab_position, parse)?
            }
            "window-width" => c.window_width = or_default(value, default.window_width, |v| cells(v, 10, "wide"))?,
            "window-height" => c.window_height = or_default(value, default.window_height, |v| cells(v, 4, "high"))?,
            "window-padding-x" => c.window_padding_x = or_default(value, default.window_padding_x, padding)?,
            "window-padding-y" => c.window_padding_y = or_default(value, default.window_padding_y, padding)?,
            "window-padding-balance" => {
                c.window_padding_balance = or_default(value, default.window_padding_balance, |v| match v {
                    "true" => Ok(PaddingBalance::True),
                    "false" => Ok(PaddingBalance::False),
                    _ => one_of(v, PADDING_BALANCE),
                })?
            }
            "window-padding-color" => {
                let parse = |v: &str| one_of(v, PADDING_COLORS);
                c.window_padding_color = or_default(value, default.window_padding_color, parse)?
            }
            "config-file" => match required(value)? {
                "" => self.includes.truncate(self.next_include),
                file => {
                    if let Some(include) = file_path(file, dir)? {
                        self.includes.push(include);
                    }
                }
            },
            _ => return Err(Error::Unknown),
        }
        Ok(())
    }
}

/// ghostty's Path.parse and expand: a file named relative to `dir` or the
/// home directory, optional with a leading `?`; an empty name, which ghostty
/// ignores, is none.
fn file_path(value: &str, dir: &Path) -> Result<Option<(PathBuf, bool)>, Error> {
    let (optional, file) = match value.strip_prefix('?') {
        Some(file) => (true, unquote(file)),
        None => (false, value),
    };
    if file.is_empty() {
        return Ok(None);
    }
    let path = real_path(&dir.join(expand_home(file)?))
        .map_err(|err| Error::Message(format!("error resolving file path {file}: {err}")))?;
    Ok(Some((path, optional)))
}

/// ghostty's theme.open with tapust's theme files: an absolute path, or a
/// name looked up in the user's `themes` directory with each extension of
/// theme files (or as it is, when it has one), then among the bundled
/// themes. Returns the file's path (shown in its errors), extension and
/// contents, or why there is none.
fn find_theme(name: &str, themes: &Path) -> Result<(PathBuf, &'static str, Vec<u8>), Vec<String>> {
    let failed = |path: &Path, err| Some(format!("failed to load theme from \"{}\": {err}", path.display()));
    let read = |path: &Path| match std::fs::metadata(path) {
        Ok(meta) if !meta.is_file() => {
            Err(Some(format!("not reading theme from \"{}\": it is not a file", path.display())))
        }
        Ok(_) => std::fs::read(path).map_err(|err| failed(path, err)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(None),
        Err(err) => Err(failed(path, err)),
    };
    let extension = |path: &Path| {
        let extension = path.extension()?.to_str()?;
        EXTENSIONS.into_iter().find(|&e| e == extension)
    };
    let extensions = format!(".{}", EXTENSIONS.join(", ."));
    if Path::new(name).is_absolute() {
        let path = PathBuf::from(name);
        let Some(extension) = extension(&path) else {
            return Err(vec![format!("theme \"{name}\" is not a theme file, which ends in {extensions}")]);
        };
        return match read(&path) {
            Ok(text) => Ok((path, extension, text)),
            Err(Some(message)) => Err(vec![message]),
            Err(None) => Err(vec![format!("failed to load theme from the path \"{name}\"")]),
        };
    }
    if name.contains('/') {
        return Err(vec![format!("theme \"{name}\" cannot include path separators unless it is an absolute path")]);
    }
    let files: Vec<(PathBuf, &str)> = match extension(Path::new(name)) {
        Some(extension) => vec![(themes.join(name), extension)],
        None => EXTENSIONS.into_iter().map(|e| (themes.join(format!("{name}.{e}")), e)).collect(),
    };
    for (path, extension) in files {
        match read(&path) {
            Ok(text) => return Ok((path, extension, text)),
            Err(Some(message)) => return Err(vec![message]),
            Err(None) => {}
        }
    }
    match themes::bundled(name) {
        Some(text) => Ok((Path::new(BUNDLED).join(format!("{name}.toml")), "toml", text)),
        None => Err(vec![
            format!("theme \"{name}\" not found in \"{}\" as a file ending in {extensions}", themes.display()),
            format!("theme \"{name}\" not found among the themes bundled with tapust"),
        ]),
    }
}

/// Where the errors of a bundled theme say they are.
const BUNDLED: &str = "(tapust's themes)";

/// ghostty's Path.expand: the real path of a file, or of a missing one the
/// path with `.` and `..` folded, so that a cycle is seen whatever the
/// paths that make it.
fn real_path(path: &Path) -> std::io::Result<PathBuf> {
    match std::fs::canonicalize(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let mut resolved = PathBuf::new();
            for part in path.components() {
                match part {
                    Component::ParentDir => {
                        resolved.pop();
                    }
                    Component::CurDir => {}
                    part => resolved.push(part),
                }
            }
            Ok(resolved)
        }
        real => real,
    }
}

fn unquote(value: &str) -> &str {
    match value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
        Some(inner) if value.len() >= 2 => inner,
        _ => value,
    }
}

fn required(value: Option<&str>) -> Result<&str, Error> {
    value.ok_or(Error::Required)
}

/// The value parsed, or the option's default for an empty value.
fn or_default<T>(value: Option<&str>, default: T, parse: impl FnOnce(&str) -> Result<T, Error>) -> Result<T, Error> {
    match required(value)? {
        "" => Ok(default),
        v => parse(v),
    }
}

/// An option that is unset by default.
fn optional<T>(value: Option<&str>, parse: impl FnOnce(&str) -> Result<T, Error>) -> Result<Option<T>, Error> {
    or_default(value, None, |v| parse(v).map(Some))
}

const CURSOR_STYLES: &[(&str, CursorShape)] = &[
    ("block", CursorShape::Block),
    ("bar", CursorShape::Bar),
    ("underline", CursorShape::Underline),
    ("block_hollow", CursorShape::BlockHollow),
];
const COPY_ON_SELECT: &[(&str, CopyOnSelect)] = &[
    ("none", CopyOnSelect::None),
    ("primary", CopyOnSelect::Primary),
    ("clipboard", CopyOnSelect::Clipboard),
    ("both", CopyOnSelect::Both),
];
const CONFIRM_CLOSE: &[(&str, ConfirmClose)] =
    &[("false", ConfirmClose::False), ("true", ConfirmClose::True), ("always", ConfirmClose::Always)];
const MODE_KEYS: &[(&str, ModeKeys)] = &[("emacs", ModeKeys::Emacs), ("vi", ModeKeys::Vi)];

const COPY_ACTIONS: &[(&str, CopyAction)] = &[
    ("copy-pipe-and-cancel", CopyAction::CopyPipeAndCancel),
    ("copy-selection", CopyAction::CopySelection),
    ("copy-selection-no-clear", CopyAction::CopySelectionNoClear),
];
const WINDOW_THEMES: &[(&str, WindowTheme)] = &[
    ("auto", WindowTheme::Auto),
    ("light", WindowTheme::Light),
    ("dark", WindowTheme::Dark),
    ("ghostty", WindowTheme::Ghostty),
];
const SHOW_TAB_BAR: &[(&str, ShowTabBar)] =
    &[("always", ShowTabBar::Always), ("auto", ShowTabBar::Auto), ("never", ShowTabBar::Never)];
const TAB_BAR_POSITIONS: &[(&str, TabBarPosition)] = &[("top", TabBarPosition::Top), ("bottom", TabBarPosition::Bottom)];
const DECORATIONS: &[(&str, Decoration)] =
    &[("auto", Decoration::Auto), ("client", Decoration::Client), ("none", Decoration::None)];
const SUBTITLES: &[(&str, Subtitle)] = &[("false", Subtitle::False), ("working-directory", Subtitle::WorkingDirectory)];
const NEW_TAB_POSITIONS: &[(&str, NewTabPosition)] =
    &[("current", NewTabPosition::Current), ("end", NewTabPosition::End)];
const PADDING_BALANCE: &[(&str, PaddingBalance)] =
    &[("false", PaddingBalance::False), ("true", PaddingBalance::True), ("equal", PaddingBalance::Equal)];
const PADDING_COLORS: &[(&str, PaddingColor)] = &[
    ("background", PaddingColor::Background),
    ("extend", PaddingColor::Extend),
    ("extend-always", PaddingColor::ExtendAlways),
];

fn one_of<T: Copy>(value: &str, values: &[(&str, T)]) -> Result<T, Error> {
    values.iter().find(|(name, _)| *name == value).map(|&(_, v)| v).ok_or(Error::Invalid)
}

/// ghostty's formatValues: the names of an enumerated option's values.
fn valid_values(key: &str) -> String {
    fn names<T>(values: &[(&'static str, T)]) -> Vec<&'static str> {
        values.iter().map(|&(name, _)| name).collect()
    }
    let names = match key {
        "cursor-style" => names(CURSOR_STYLES),
        "copy-on-select" => names(COPY_ON_SELECT),
        "confirm-close-surface" => names(CONFIRM_CLOSE),
        "tmux-mode-keys" => names(MODE_KEYS),
        "tmux-copy-action" => names(COPY_ACTIONS),
        "window-theme" => names(WINDOW_THEMES),
        "window-show-tab-bar" => names(SHOW_TAB_BAR),
        "tab-bar-position" => names(TAB_BAR_POSITIONS),
        "window-decoration" => names(DECORATIONS),
        "window-subtitle" => names(SUBTITLES),
        "window-new-tab-position" => names(NEW_TAB_POSITIONS),
        "window-padding-balance" => names(PADDING_BALANCE),
        "window-padding-color" => names(PADDING_COLORS),
        _ => return String::new(),
    };
    format!(", valid values are: {}", names.join(", "))
}

/// ghostty's parseBool.
fn boolean(value: &str) -> Result<bool, Error> {
    match value {
        "1" | "t" | "T" | "true" => Ok(true),
        "0" | "f" | "F" | "false" => Ok(false),
        _ => Err(Error::Invalid),
    }
}

/// A boolean option: alone it is true, and an empty value is its default.
fn flag(value: Option<&str>, default: bool) -> Result<bool, Error> {
    match value {
        None => Ok(true),
        value => or_default(value, default, boolean),
    }
}

/// ghostty's WindowDecoration.parseCLI, which takes booleans too.
fn decoration(value: &str) -> Result<Decoration, Error> {
    if value == "server" {
        let hint = "tapust cannot ask the compositor to draw the decorations, valid values are: auto, client, none";
        return Err(Error::Hint(hint.to_owned()));
    }
    match boolean(value) {
        Ok(true) => Ok(Decoration::Auto),
        Ok(false) => Ok(Decoration::None),
        Err(_) => one_of(value, DECORATIONS),
    }
}

/// An opacity from `min` to 1, which ghostty would clamp to that range
/// without a word.
/// A positive length in pixels: `40px` or `40`.
fn pixels(value: &str) -> Result<f64, Error> {
    let v: f64 = value.strip_suffix("px").unwrap_or(value).parse().map_err(|_| Error::Invalid)?;
    if !(v > 0.0 && v.is_finite()) {
        return Err(Error::Hint("it must be more than 0".to_owned()));
    }
    Ok(v)
}

/// A duration in ghostty's syntax, with the units that make sense for a
/// transition: `150ms`, `1s`, or `0`.
fn duration(value: &str) -> Result<Duration, Error> {
    if value == "0" {
        return Ok(Duration::ZERO);
    }
    let (digits, unit) = value.split_at(value.find(|c: char| !c.is_ascii_digit()).unwrap_or(value.len()));
    let n: u64 = digits.parse().map_err(|_| Error::Invalid)?;
    match unit {
        "ms" => Ok(Duration::from_millis(n)),
        "s" => Ok(Duration::from_secs(n)),
        _ => Err(Error::Hint("it must be a duration such as 150ms".to_owned())),
    }
}

fn fraction(value: &str, min: f64) -> Result<f64, Error> {
    let v: f64 = value.parse().map_err(|_| Error::Invalid)?;
    if !(min..=1.0).contains(&v) {
        return Err(Error::Hint(format!("it must be from {min} to 1")));
    }
    Ok(v)
}

/// window-width or -height: 0 for none, else at least `min` cells, which
/// ghostty would make of a smaller size without a word.
fn cells(value: &str, min: u32, side: &str) -> Result<u32, Error> {
    let cells = integer(value).ok_or(Error::Invalid)?;
    if cells != 0 && cells < min {
        return Err(Error::Hint(format!("a window is at least {min} cells {side}")));
    }
    Ok(cells)
}

/// ghostty's WindowPadding: one number of points for both sides, or two
/// separated by a comma.
fn padding(value: &str) -> Result<(u32, u32), Error> {
    let points = |v: &str| v.trim_matches([' ', '\t']).parse::<u32>().map_err(|_| Error::Invalid);
    match value.split_once(',') {
        Some((start, end)) => Ok((points(start)?, points(end)?)),
        None => {
            let both = points(value)?;
            Ok((both, both))
        }
    }
}

/// Zig's parseInt with base 0: decimal, or `0x`, `0o` or `0b` digits, with
/// underscores between digits.
fn integer(value: &str) -> Option<u32> {
    let value = value.strip_prefix('+').unwrap_or(value);
    let (radix, digits) = match value.get(..2).map(str::to_ascii_lowercase).as_deref() {
        Some("0x") => (16, &value[2..]),
        Some("0o") => (8, &value[2..]),
        Some("0b") => (2, &value[2..]),
        _ => (10, value),
    };
    let well_formed = !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !digits.starts_with('_')
        && !digits.ends_with('_')
        && !digits.contains("__");
    well_formed.then(|| u32::from_str_radix(&digits.replace('_', ""), radix).ok()).flatten()
}

fn font_size(value: &str) -> Result<f32, Error> {
    let points: f32 = value.parse().map_err(|_| Error::Invalid)?;
    if !(MIN_POINTS..=MAX_POINTS).contains(&points) {
        return Err(Error::Hint(format!("tapust's font sizes are from {MIN_POINTS} to {MAX_POINTS} points")));
    }
    Ok(points)
}

/// ghostty's Command.parseCLI.
fn command(value: &str) -> Result<Command, Error> {
    let value = value.trim_matches(' ');
    let (direct, line) = match value.split_once(':') {
        Some(("direct", line)) => (true, line),
        Some(("shell", line)) => (false, line),
        _ => (false, value),
    };
    let line = line.trim_matches(' ');
    if line.is_empty() {
        return Err(Error::Required);
    }
    Ok(match direct {
        true => Command::Direct(line.split(' ').filter(|w| !w.is_empty()).map(str::to_owned).collect()),
        false => Command::Shell(line.to_owned()),
    })
}

/// ghostty's WorkingDirectory: `home`, `inherit`, or an absolute path or
/// one under `~/`.
fn working_directory(value: &str) -> Result<WorkingDirectory, Error> {
    Ok(match unquote(value.trim()) {
        "home" => WorkingDirectory::Home,
        "inherit" => WorkingDirectory::Inherit,
        path => {
            let path = expand_home(path)?;
            if !path.is_absolute() {
                let hint = "it must be home, inherit, an absolute path or one that starts with ~/";
                return Err(Error::Hint(hint.to_owned()));
            }
            WorkingDirectory::Path(path)
        }
    })
}

/// A path with a leading `~/` in the home directory.
fn expand_home(path: &str) -> Result<PathBuf, Error> {
    match path.strip_prefix("~/") {
        Some(rest) => Ok(home().ok_or(Error::Message("no home directory to expand ~/ in".to_owned()))?.join(rest)),
        None => Ok(PathBuf::from(path)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bindings::tests::{ch, press};
    use term::Rgb;
    use crate::bindings::{Binding, FontSize};
    use winit::keyboard::ModifiersState as M;

    fn fonts(name: &str) -> bool {
        matches!(name, "JetBrains Mono" | "Fira Code" | "monospace")
    }

    /// The configuration of `text` read as the file `/c/config.<extension>`,
    /// and its diagnostics as the error dialog lists them.
    fn parse_as(extension: &str, text: &[u8]) -> (Config, Vec<String>) {
        let mut loader = Loader::new(&fonts);
        loader.file(Path::new(&format!("/c/config.{extension}")), text);
        (loader.config, loader.diagnostics.iter().map(ToString::to_string).collect())
    }

    /// `text` read as `/c/config.toml`.
    fn parse(text: &str) -> (Config, Vec<String>) {
        parse_as("toml", text.as_bytes())
    }

    fn ok(text: &str) -> Config {
        let (config, diagnostics) = parse(text);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        config
    }

    fn errors(text: &str) -> Vec<String> {
        parse(text).1
    }

    /// The diagnostic of the setting `path` of `/c/config.toml`.
    fn error(path: &str, message: &str) -> String {
        format!("/c/config.toml: {path}: {message}")
    }

    fn rgb(v: u32) -> Rgb {
        Rgb { r: (v >> 16) as u8, g: (v >> 8) as u8, b: v as u8 }
    }

    #[test]
    fn an_empty_file_is_the_default() {
        assert_eq!(ok(""), Config::default());
        assert_eq!(ok("\n# only a comment\n\n"), Config::default());
        for (extension, text) in [("yaml", ""), ("yml", "# only a comment\n"), ("json", "{}"), ("jsonc", "// none\n{}")] {
            assert_eq!(parse_as(extension, text.as_bytes()), (Config::default(), vec![]), "{extension}");
        }
        let c = Config::default();
        assert_eq!((c.font_family(), c.font_size), ("JetBrains Mono", 12.0));
        assert_eq!((c.scheme.background, c.scheme.foreground), (rgb(0x282c34), rgb(0xffffff)));
        assert_eq!(c.scheme.palette[1], rgb(0xcc6666));
        assert_eq!(c.tmux_prefix, Some(mux::DEFAULT_PREFIX));
        assert_eq!(c.term_palette().cursor, None);
    }

    const EVERY_SETTING_TOML: &str = r#"
theme = "Tomorrow Night"
keybind = ["ctrl+shift+t=new_window"]

[font]
family = "Fira Code"
size = 13

[cursor]
style = "bar"
blink = false

[window]
theme = "dark"
decoration = "client"
subtitle = "working-directory"
width = 100
height = 30
background-opacity = 0.95
background-opacity-cells = true
padding-x = [2, 4]
padding-y = 3
padding-balance = "equal"
padding-color = "extend"
confirm-close = "always"

[tab-bar]
show = "always"
position = "bottom"
new-tab-position = "end"

[terminal]
command = "fish"
working-directory = "home"
copy-on-select = "clipboard"
scrollback-lines = 5000

[split]
unfocused-opacity = 0.5
resize-step = 40
resize-transition = "150ms"
inherit-profile = true

[tmux]
prefix = "C-a"
mode-keys = "vi"
copy-action = "copy-selection"

[profiles]
default = "Ubuntu"
list = [
  { name = "Ubuntu", command = "wsl.exe -d Ubuntu" },
  { name = "PowerShell", command = "direct:pwsh -NoLogo" },
]
"#;

    const EVERY_SETTING_YAML: &str = r#"
theme: Tomorrow Night
keybind: ["ctrl+shift+t=new_window"]
font: {family: Fira Code, size: 13}
cursor: {style: bar, blink: false}
window:
  theme: dark
  decoration: client
  subtitle: working-directory
  width: 100
  height: 30
  background-opacity: 0.95
  background-opacity-cells: true
  padding-x: [2, 4]
  padding-y: 3
  padding-balance: equal
  padding-color: extend
  confirm-close: always
tab-bar: {show: always, position: bottom, new-tab-position: end}
terminal:
  command: fish
  working-directory: home
  copy-on-select: clipboard
  scrollback-lines: 5000
split: {unfocused-opacity: 0.5, resize-step: 40, resize-transition: 150ms, inherit-profile: true}
tmux: {prefix: C-a, mode-keys: vi, copy-action: copy-selection}
profiles:
  default: Ubuntu
  list:
    - name: Ubuntu
      command: wsl.exe -d Ubuntu
    - name: PowerShell
      command: "direct:pwsh -NoLogo"
"#;

    const EVERY_SETTING_JSON: &str = r#"{
"theme": "Tomorrow Night", "keybind": ["ctrl+shift+t=new_window"],
"font": {"family": "Fira Code", "size": 13}, "cursor": {"style": "bar", "blink": false},
"window": {"theme": "dark", "decoration": "client", "subtitle": "working-directory", "width": 100, "height": 30,
  "background-opacity": 0.95, "background-opacity-cells": true, "padding-x": [2, 4], "padding-y": 3,
  "padding-balance": "equal", "padding-color": "extend", "confirm-close": "always"},
"tab-bar": {"show": "always", "position": "bottom", "new-tab-position": "end"},
"terminal": {"command": "fish", "working-directory": "home", "copy-on-select": "clipboard", "scrollback-lines": 5000},
"split": {"unfocused-opacity": 0.5, "resize-step": 40, "resize-transition": "150ms", "inherit-profile": true},
"tmux": {"prefix": "C-a", "mode-keys": "vi", "copy-action": "copy-selection"},
"profiles": {"default": "Ubuntu", "list": [{"name": "Ubuntu", "command": "wsl.exe -d Ubuntu"},
  {"name": "PowerShell", "command": "direct:pwsh -NoLogo"}]}
}"#;

    // Every setting of every table sets the option it names, in each
    // format alike.
    #[test]
    fn the_four_formats_set_every_option_alike() {
        let mut expected = Config {
            font_family: Some("Fira Code".to_owned()),
            font_size: 13.0,
            cursor_style: CursorShape::Bar,
            cursor_style_blink: Some(false),
            theme: Some(Theme { light: "Tomorrow Night".to_owned(), dark: "Tomorrow Night".to_owned() }),
            window_theme: WindowTheme::Dark,
            window_decoration: Decoration::Client,
            window_subtitle: Subtitle::WorkingDirectory,
            window_width: 100,
            window_height: 30,
            background_opacity: 0.95,
            background_opacity_cells: true,
            window_padding_x: (2, 4),
            window_padding_y: (3, 3),
            window_padding_balance: PaddingBalance::Equal,
            window_padding_color: PaddingColor::Extend,
            confirm_close_surface: ConfirmClose::Always,
            window_show_tab_bar: ShowTabBar::Always,
            tab_bar_position: TabBarPosition::Bottom,
            window_new_tab_position: NewTabPosition::End,
            command: Some(Command::Shell("fish".to_owned())),
            working_directory: WorkingDirectory::Home,
            copy_on_select: CopyOnSelect::Clipboard,
            scrollback_lines: 5000,
            unfocused_split_opacity: 0.5,
            split_resize_step: Some(40.0),
            split_resize_transition: Duration::from_millis(150),
            split_inherit_profile: true,
            tmux_prefix: mux::parse_key("C-a").unwrap(),
            tmux_mode_keys: Some(ModeKeys::Vi),
            tmux_copy_action: CopyAction::CopySelection,
            default_profile: Some("Ubuntu".to_owned()),
            profiles: vec![
                Profile { name: "Ubuntu".to_owned(), command: Command::Shell("wsl.exe -d Ubuntu".to_owned()) },
                Profile { name: "PowerShell".to_owned(), command: Command::Direct(vec!["pwsh".into(), "-NoLogo".into()]) },
            ],
            ..Config::default()
        };
        expected.keybind.parse("ctrl+shift+t=new_window").unwrap();
        let jsonc = format!("// every setting\n{},\n", EVERY_SETTING_JSON.trim_end_matches('}').trim_end()) + "}";
        for (extension, text) in [
            ("toml", EVERY_SETTING_TOML),
            ("yaml", EVERY_SETTING_YAML),
            ("yml", EVERY_SETTING_YAML),
            ("json", EVERY_SETTING_JSON),
            ("jsonc", jsonc.as_str()),
        ] {
            let (config, diagnostics) = parse_as(extension, text.as_bytes());
            assert!(diagnostics.is_empty(), "{extension}: {diagnostics:?}");
            assert_eq!(config, expected, "{extension}");
        }
    }

    // A setting that cannot be applied names itself as the file does and
    // leaves its option; the others still apply, and the errors come in
    // the file's order.
    #[test]
    fn errors_name_their_setting_and_the_rest_applies() {
        let (c, d) = parse(concat!(
            "foo = \"bar\"\n",
            "font = 13\n",
            "keybind = \"ctrl+a=select_all\"\n",
            "[cursor]\nstyle = \"beam\"\n",
            "[terminal]\nscrollback-lines = \"nope\"\ncommand = { line = \"fish\" }\n",
            "[tmux]\nprefix = \"X-a\"\nweight = 1\n",
            "[split]\nresize-step = 12\n",
        ));
        assert_eq!(
            d,
            [
                error("foo", "unknown field"),
                error("font", "it must be a table of settings"),
                error("keybind", "it must be a list"),
                error("cursor.style", "invalid value \"beam\", valid values are: block, bar, underline, block_hollow"),
                error("terminal.scrollback-lines", "invalid value \"nope\""),
                error("terminal.command", "it must be one value"),
                error("tmux.prefix", "bad key: X-a"),
                error("tmux.weight", "unknown field"),
            ]
        );
        assert_eq!(c.split_resize_step, Some(12.0));
        for (extension, text) in [
            ("yaml", "foo: 1\ncursor: {style: beam}\nbar: 2\n"),
            ("json", r#"{"foo": 1, "cursor": {"style": "beam"}, "bar": 2}"#),
        ] {
            let d = parse_as(extension, text.as_bytes()).1;
            let paths: Vec<&str> = d.iter().map(|d| d.split(": ").nth(1).unwrap()).collect();
            assert_eq!(paths, ["foo", "cursor.style", "bar"], "{extension}");
        }
    }

    // A file that does not read says where, when its reader knows.
    #[test]
    fn syntax_errors_name_their_line_and_column() {
        let at = |extension: &str, text: &str| {
            let d = parse_as(extension, text.as_bytes()).1;
            assert_eq!(d.len(), 1, "{d:?}");
            d[0].split(' ').next().unwrap().to_owned()
        };
        assert_eq!(at("toml", "[font]\nsize = = 3\n"), "/c/config.toml:2:8:");
        assert_eq!(at("json", "{\"font\": {\"size\": }}"), "/c/config.json:1:19:");
        assert!(at("yaml", "font:\n  size: [13\n").starts_with("/c/config.yaml:"));
        assert_eq!(parse_as("toml", b"[font]\n\xff").1, ["/c/config.toml:2:1: it is not UTF-8"]);
        assert_eq!(parse_as("toml", b"13").1.len(), 1);
        assert_eq!(parse_as("json", b"13").1, ["/c/config.json: the file must be a table of settings"]);
    }

    // JSON's and YAML's null set an option back to its default.
    #[test]
    fn null_resets_the_option() {
        let text = br#"{"font": {"size": null, "family": null}, "cursor": {"style": null, "blink": null},
            "keybind": null, "theme": null, "profiles": {"list": null, "default": null}}"#;
        let (c, d) = parse_as("json", text);
        assert!(d.is_empty(), "{d:?}");
        assert_eq!(c, Config::default());
    }

    #[test]
    fn one_font_family_that_the_system_has() {
        assert_eq!(ok("[font]\nfamily = \"Fira Code\"").font_family(), "Fira Code");
        assert_eq!(ok("[font]\nfamily = \"monospace\"").font_family(), "monospace");
        assert_eq!(ok("[font]\nfamily = \"\"").font_family, None);
        assert_eq!(
            errors("[font]\nfamily = \"Comic Sans\""),
            [error("font.family", "invalid value \"Comic Sans\", no font family has that name")]
        );
    }

    #[test]
    fn font_sizes_within_what_tapust_draws() {
        assert_eq!(ok("[font]\nsize = 13.5").font_size, 13.5);
        assert_eq!(ok("[font]\nsize = 72").font_size, 72.0);
        for size in ["3.9", "73", "\"big\"", "\"NaN\"", "\"inf\""] {
            let shown = size.trim_matches('"');
            let message = match shown {
                "big" => format!("invalid value \"{shown}\""),
                _ => format!("invalid value \"{shown}\", tapust's font sizes are from 4 to 72 points"),
            };
            assert_eq!(errors(&format!("[font]\nsize = {size}")), [error("font.size", &message)]);
        }
    }

    // Colors are the theme file's alone.
    #[test]
    fn colors_cannot_be_set_here() {
        for key in COLORS {
            let message = error(key, "colors are set in the theme file that theme names");
            assert_eq!(errors(&format!("{key} = \"#102030\"")), [message]);
        }
    }

    // The terminal's cursor color is the theme's when it is a color, not
    // the cell's colors, which only the drawing knows.
    #[test]
    fn the_terminals_cursor_is_a_themes_color() {
        let mut c = Config::default();
        assert_eq!(c.term_palette().cursor, None);
        c.scheme.cursor = Some(scheme::TerminalColor::Rgb(rgb(0xffffff)));
        assert_eq!(c.term_palette().cursor, Some(rgb(0xffffff)));
        c.scheme.cursor = Some(scheme::TerminalColor::CellForeground);
        assert_eq!(c.term_palette().cursor, None);
    }

    #[test]
    fn cursor_style_and_blink() {
        let c = ok("[cursor]\nstyle = \"block_hollow\"\nblink = false");
        assert_eq!((c.cursor_style, c.cursor_style_blink), (CursorShape::BlockHollow, Some(false)));
        // ghostty's other ways of writing a boolean.
        for (text, blink) in [("\"t\"", Some(true)), ("1", Some(true)), ("\"F\"", Some(false)), ("0", Some(false))] {
            assert_eq!(ok(&format!("[cursor]\nblink = {text}")).cursor_style_blink, blink);
        }
        assert_eq!(errors("[cursor]\nblink = \"yes\""), [error("cursor.blink", "invalid value \"yes\"")]);
        let shapes = [("bar", CursorShape::Bar), ("underline", CursorShape::Underline), ("block", CursorShape::Block)];
        for (text, shape) in shapes {
            assert_eq!(ok(&format!("[cursor]\nstyle = \"{text}\"")).cursor_style, shape);
        }
    }

    #[test]
    fn profiles_are_a_list_in_order() {
        let shell = |line: &str| Command::Shell(line.to_owned());
        // A name given again keeps its place; `=` may be in names and commands.
        let c = ok(r#"[profiles]
default = "b"
list = [{ name = "a=1", command = "x" }, { name = "b", command = "y" }, { name = "a=1", command = "env A=1 x" }]
"#);
        let expected = [
            Profile { name: "a=1".into(), command: shell("env A=1 x") },
            Profile { name: "b".into(), command: shell("y") },
        ];
        assert_eq!((c.profiles.as_slice(), c.default_profile.as_deref()), (&expected[..], Some("b")));
        assert!(!ok("").split_inherit_profile);
        assert!(ok("[split]\ninherit-profile = true").split_inherit_profile);
        let profile = "a profile is { name = NAME, command = COMMAND }";
        assert_eq!(
            errors(r#"[profiles]
list = [{ name = "a" }, { name = "b", command = "" }, { name = "c", command = "x", icon = "i" }, { name = "d", command = "direct:" }, "e"]
"#),
            [
                error("profiles.list[0]", profile),
                error("profiles.list[1]", profile),
                error("profiles.list[2]", profile),
                error("profiles.list[3].command", "it must be a command line"),
                error("profiles.list[4]", profile),
            ]
        );
        assert_eq!(errors("[profiles]\nlist = \"a\""), [error("profiles.list", "it must be a list of { name, command }")]);
    }

    #[test]
    fn commands_as_ghostty_takes_them() {
        let command = |line: &str| ok(&format!("[terminal]\ncommand = \"{line}\"")).command;
        let shell = |line: &str| Some(Command::Shell(line.to_owned()));
        assert_eq!(command("fish -l"), shell("fish -l"));
        assert_eq!(command("shell: nvim 'a b'"), shell("nvim 'a b'"));
        assert_eq!(command("foo:bar"), shell("foo:bar"));
        assert_eq!(command("direct:nvim  a b"), Some(Command::Direct(vec!["nvim".into(), "a".into(), "b".into()])));
        assert_eq!(errors("[terminal]\ncommand = \"direct:\""), [error("terminal.command", "value required")]);
    }

    #[test]
    fn working_directories() {
        let directory = |text: &str| ok(&format!("[terminal]\nworking-directory = \"{text}\"")).working_directory;
        assert_eq!(directory("home"), WorkingDirectory::Home);
        assert_eq!(directory("inherit"), WorkingDirectory::Inherit);
        assert_eq!(directory("/tmp"), WorkingDirectory::Path("/tmp".into()));
        assert_eq!(directory("~/src"), WorkingDirectory::Path(home().unwrap().join("src")));
        assert_eq!(
            errors("[terminal]\nworking-directory = \"src\""),
            [error(
                "terminal.working-directory",
                "invalid value \"src\", it must be home, inherit, an absolute path or one that starts with ~/"
            )]
        );
    }

    #[test]
    fn copy_on_select_and_confirm_close() {
        for (text, mode) in [
            ("\"none\"", CopyOnSelect::None),
            ("\"primary\"", CopyOnSelect::Primary),
            ("\"clipboard\"", CopyOnSelect::Clipboard),
            ("\"both\"", CopyOnSelect::Both),
            ("true", CopyOnSelect::Primary),
            ("false", CopyOnSelect::None),
        ] {
            assert_eq!(ok(&format!("[terminal]\ncopy-on-select = {text}")).copy_on_select, mode);
        }
        assert_eq!(
            errors("[terminal]\ncopy-on-select = \"yes\""),
            [error("terminal.copy-on-select", "invalid value \"yes\", valid values are: none, primary, clipboard, both")]
        );
        let confirms = [("false", ConfirmClose::False), ("true", ConfirmClose::True), ("\"always\"", ConfirmClose::Always)];
        for (text, confirm) in confirms {
            assert_eq!(ok(&format!("[window]\nconfirm-close = {text}")).confirm_close_surface, confirm);
        }
        assert_eq!(
            errors("[window]\nconfirm-close = \"never\""),
            [error("window.confirm-close", "invalid value \"never\", valid values are: false, true, always")]
        );
    }

    #[test]
    fn scrollback_lines() {
        let lines = |text: &str| ok(&format!("[terminal]\nscrollback-lines = {text}")).scrollback_lines;
        assert_eq!((lines("0"), lines("1_000_000"), lines("0x100")), (0, 1_000_000, 256));
        for bad in ["-1", "1.5", "4294967296", "\"lots\""] {
            let message = format!("invalid value \"{}\"", bad.trim_matches('"'));
            assert_eq!(errors(&format!("[terminal]\nscrollback-lines = {bad}")), [error("terminal.scrollback-lines", &message)]);
        }
    }

    #[test]
    fn split_resize_step_and_transition() {
        let step = |text: &str| ok(&format!("[split]\nresize-step = {text}")).split_resize_step;
        assert_eq!(Config::default().split_resize_step, None);
        assert_eq!((step("\"40px\""), step("12.5")), (Some(40.0), Some(12.5)));
        assert_eq!(errors("[split]\nresize-step = 0").len(), 1);
        assert_eq!(errors("[split]\nresize-step = \"wide\""), [error("split.resize-step", "invalid value \"wide\"")]);
        let transition = |text: &str| ok(&format!("[split]\nresize-transition = {text}")).split_resize_transition;
        assert_eq!(Config::default().split_resize_transition, Duration::ZERO);
        assert_eq!((transition("\"150ms\""), transition("\"1s\""), transition("0")), (
            Duration::from_millis(150),
            Duration::from_secs(1),
            Duration::ZERO
        ));
        assert_eq!(errors("[split]\nresize-transition = \"ms\""), [error("split.resize-transition", "invalid value \"ms\"")]);
        assert_eq!(errors("[split]\nresize-transition = \"2m\"").len(), 1);
    }

    #[test]
    fn tmux_options() {
        let tmux = |text: &str| ok(&format!("[tmux]\n{text}"));
        assert_eq!(tmux("prefix = \"C-a\"").tmux_prefix, mux::parse_key("C-a").unwrap());
        assert_eq!(tmux("prefix = \"None\"").tmux_prefix, None);
        assert_eq!(tmux("mode-keys = \"vi\"").tmux_mode_keys, Some(ModeKeys::Vi));
        assert_eq!(tmux("mode-keys = \"emacs\"").tmux_mode_keys, Some(ModeKeys::Emacs));
        assert_eq!(
            errors("[tmux]\nmode-keys = \"Vi\""),
            [error("tmux.mode-keys", "invalid value \"Vi\", valid values are: emacs, vi")]
        );
        // The copy keys copy and leave copy mode, as tmux's tables bind them.
        assert_eq!(Config::default().tmux_copy_action, CopyAction::CopyPipeAndCancel);
        assert_eq!(tmux("copy-action = \"copy-selection\"").tmux_copy_action, CopyAction::CopySelection);
        assert_eq!(tmux("copy-action = \"copy-selection-no-clear\"").tmux_copy_action, CopyAction::CopySelectionNoClear);
        let invalid = "invalid value \"copy-pipe\", valid values are: copy-pipe-and-cancel, copy-selection, copy-selection-no-clear";
        assert_eq!(errors("[tmux]\ncopy-action = \"copy-pipe\""), [error("tmux.copy-action", invalid)]);
    }

    #[test]
    fn keybinds_add_clear_and_reset() {
        let press = |c: &Config, key: &str, mods| c.keybind.lookup(&press(ch(key), mods)).map(|b| b.binding);
        let ctrl_shift = M::CONTROL | M::SHIFT;
        let c = ok("keybind = [\"ctrl+shift+k=increase_font_size:2\", \"ctrl+shift+c=unbind\"]");
        assert_eq!(press(&c, "K", ctrl_shift), Some(Binding::FontSize(FontSize::Increase(2.0))));
        assert_eq!(press(&c, "C", ctrl_shift), None);
        assert_eq!(press(&c, "V", ctrl_shift), Some(Binding::Paste { primary: false }));
        let c = ok("keybind = [\"clear\", \"ctrl+shift+k=select_all\"]");
        assert_eq!(press(&c, "V", ctrl_shift), None);
        assert_eq!(press(&c, "K", ctrl_shift), Some(Binding::SelectAll));
        assert_eq!(parse_as("json", br#"{"keybind": ["clear", null]}"#).0.keybind, Keybinds::default());
        assert_eq!(errors("keybind = [\"ctrl+a=new_tab\"]"), [error("keybind[0]", "invalid value \"ctrl+a=new_tab\"")]);
    }

    /// A fresh directory under target/ for a test's files.
    fn test_dir(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("themes")).unwrap();
        std::fs::canonicalize(dir).unwrap()
    }

    fn write(dir: &Path, name: &str, text: &str) {
        std::fs::write(dir.join(name), text).unwrap();
    }

    /// The configuration `dir/config.toml` loads, with `dir/themes` for the
    /// user's themes, for a light or `dark` desktop.
    fn load_dir(dir: &Path, dark: bool) -> (Config, Vec<String>) {
        let mut loader = Loader::new(&fonts);
        loader.load(&dir.join("config.toml"));
        loader.load_theme(&dir.join("themes"), dark);
        (loader.config, loader.diagnostics.iter().map(ToString::to_string).collect())
    }

    // The files `config-file` names, in any of the formats, load after the
    // file that names them, each once.
    #[test]
    fn config_files_load_after_the_file_that_names_them() {
        let dir = test_dir("test-config-files");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        write(
            &dir,
            "config.toml",
            "config-file = [\"sub/a.yaml\", \"?missing.toml\", \"gone.toml\", \"x.ini\"]\n\
             [font]\nsize = 14\n[terminal]\nscrollback-lines = 111\n",
        );
        write(&dir, "sub/a.yaml", "font:\n  size: 15\nconfig-file: [\"./b.json\", \"../config.toml\", \"?\"]\n");
        write(&dir, "sub/b.json", "{\"terminal\": {\"scrollback-lines\": 222}, \"bogus\": 1}");
        write(&dir, "x.ini", "a = 1\n");
        let (c, d) = load_dir(&dir, false);
        assert_eq!((c.font_size, c.scrollback_lines), (15.0, 222));
        let dir = dir.display();
        assert_eq!(
            d,
            [
                format!("error opening config-file {dir}/gone.toml: No such file or directory (os error 2)"),
                format!("{dir}/x.ini: the file must end in .toml, .yaml, .yml, .json, .jsonc"),
                format!("{dir}/sub/b.json: bogus: unknown field"),
                format!("config-file {dir}/config.toml: cycle detected"),
            ]
        );
    }

    // tapust reads the one configuration file there is; two of them, or
    // only ghostty's `config` of old, are errors.
    #[test]
    fn the_configuration_file_is_the_one_there_is() {
        let dir = test_dir("test-config-find");
        assert_eq!(find(&dir), Ok(None));
        write(&dir, "config", "font-size = 13\n");
        let old = find(&dir).unwrap_err();
        assert!(old.starts_with(&format!("{}/config is no longer read", dir.display())), "{old}");
        write(&dir, "config.jsonc", "{}");
        assert_eq!(find(&dir), Ok(Some(dir.join("config.jsonc"))));
        write(&dir, "config.yml", "");
        let d = dir.display();
        assert_eq!(
            find(&dir),
            Err(format!("only one configuration file is read, and there are {d}/config.yml and {d}/config.jsonc"))
        );
    }

    #[test]
    fn tab_bar_settings() {
        assert_eq!(ok("[tab-bar]\nshow = \"always\"").window_show_tab_bar, ShowTabBar::Always);
        assert_eq!(ok("[tab-bar]\nshow = \"never\"").window_show_tab_bar, ShowTabBar::Never);
        assert_eq!(ok("").tab_bar_position, TabBarPosition::Top);
        assert_eq!(ok("[tab-bar]\nposition = \"bottom\"").tab_bar_position, TabBarPosition::Bottom);
        assert_eq!(
            errors("[tab-bar]\nposition = \"left\"\nshow = \"maybe\""),
            [
                error("tab-bar.position", "invalid value \"left\", valid values are: top, bottom"),
                error("tab-bar.show", "invalid value \"maybe\", valid values are: always, auto, never"),
            ]
        );
    }

    /// GTK's options and the ghostty names of the options are unknown.
    #[test]
    fn other_names_are_unknown() {
        assert_eq!(
            errors("gtk-titlebar = false\nfont-size = 13\n[window]\ntitlebar-background = \"#000\""),
            [error("gtk-titlebar", "unknown field"), error("font-size", "unknown field"), error("window.titlebar-background", "unknown field")]
        );
    }

    #[test]
    fn window_colors_and_opacity() {
        let c = ok("[window]\ntheme = \"ghostty\"\nbackground-opacity = 0.8\nbackground-opacity-cells = true\n\
                    [split]\nunfocused-opacity = 0.4");
        assert_eq!((c.window_theme, c.background_opacity), (WindowTheme::Ghostty, 0.8));
        assert!(c.background_opacity_cells);
        assert_eq!(c.unfocused_split_opacity, 0.4);
        let themes = [("auto", WindowTheme::Auto), ("light", WindowTheme::Light), ("dark", WindowTheme::Dark)];
        for (text, theme) in themes {
            assert_eq!(ok(&format!("[window]\ntheme = \"{text}\"")).window_theme, theme);
        }
        assert_eq!(ok("[window]\nbackground-opacity = 0\n[split]\nunfocused-opacity = 1").background_opacity, 0.0);
        assert_eq!(
            errors("[window]\nbackground-opacity = 1.5\ntheme = \"X\"\n[split]\nunfocused-opacity = 0.1"),
            [
                error("window.background-opacity", "invalid value \"1.5\", it must be from 0 to 1"),
                error("window.theme", "invalid value \"X\", valid values are: auto, light, dark, ghostty"),
                error("split.unfocused-opacity", "invalid value \"0.1\", it must be from 0.15 to 1"),
            ]
        );
    }

    #[test]
    fn window_decoration_takes_booleans_but_not_server() {
        for (text, decoration) in [
            ("true", Decoration::Auto),
            ("false", Decoration::None),
            ("\"client\"", Decoration::Client),
            ("\"none\"", Decoration::None),
        ] {
            assert_eq!(ok(&format!("[window]\ndecoration = {text}")).window_decoration, decoration, "{text}");
        }
        assert_eq!(
            errors("[window]\ndecoration = \"server\""),
            [error(
                "window.decoration",
                "invalid value \"server\", tapust cannot ask the compositor to draw the decorations, valid values are: auto, client, none"
            )]
        );
        assert_eq!(
            errors("[window]\ndecoration = \"ssd\""),
            [error("window.decoration", "invalid value \"ssd\", valid values are: auto, client, none")]
        );
    }

    #[test]
    fn window_size_padding_subtitle_and_new_tabs() {
        let c = ok("[window]\nwidth = 100\nheight = 0x20\npadding-x = 4\npadding-y = [1, 6]\npadding-balance = true\n\
                    padding-color = \"extend-always\"\nsubtitle = \"working-directory\"\n\
                    [tab-bar]\nnew-tab-position = \"end\"");
        assert_eq!((c.window_width, c.window_height), (100, 32));
        assert_eq!((c.window_padding_x, c.window_padding_y), ((4, 4), (1, 6)));
        assert_eq!(c.window_padding_balance, PaddingBalance::True);
        assert_eq!(c.window_padding_color, PaddingColor::ExtendAlways);
        assert_eq!((c.window_subtitle, c.window_new_tab_position), (Subtitle::WorkingDirectory, NewTabPosition::End));
        assert_eq!(ok("[window]\npadding-balance = \"equal\"").window_padding_balance, PaddingBalance::Equal);
        assert_eq!(ok("[window]\nwidth = 0\nheight = 4").window_height, 4);
        assert_eq!(
            errors("[window]\nwidth = 9\nheight = 3\npadding-x = [1, \"x\"]\npadding-y = -1\npadding-color = \"extended\"\n\
                    [tab-bar]\nnew-tab-position = \"start\"\n[cursor]\nstyle = [\"bar\"]"),
            [
                error("window.width", "invalid value \"9\", a window is at least 10 cells wide"),
                error("window.height", "invalid value \"3\", a window is at least 4 cells high"),
                error("window.padding-x", "invalid value \"1,x\""),
                error("window.padding-y", "invalid value \"-1\""),
                error("window.padding-color", "invalid value \"extended\", valid values are: background, extend, extend-always"),
                error("tab-bar.new-tab-position", "invalid value \"start\", valid values are: current, end"),
                error("cursor.style", "it must be one value"),
            ]
        );
        assert_eq!(
            errors("[window]\npadding-x = [1, 2, 3]"),
            [error("window.padding-x", "it must be a number, or two for both sides")]
        );
    }

    #[test]
    fn themes_are_a_name_or_a_light_and_dark_pair() {
        let same = |name: &str| Some(Theme { light: name.to_owned(), dark: name.to_owned() });
        assert_eq!(ok("theme = \"Tomorrow Night\"").theme, same("Tomorrow Night"));
        assert_eq!(ok("theme = \"/t/x\"").theme, same("/t/x"));
        // A colon is no pair: a Windows path has one.
        assert_eq!(ok(r#"theme = 'C:\themes\x.toml'"#).theme, same(r"C:\themes\x.toml"));
        let home = home().unwrap().join("t").to_string_lossy().into_owned();
        assert_eq!(ok("theme = \"~/t\"").theme, same(&home));
        let pair = Theme { light: "Day".to_owned(), dark: "Night Owl".to_owned() };
        assert!(pair.conditional() && !Theme { light: "x".to_owned(), dark: "x".to_owned() }.conditional());
        assert_eq!(ok("theme = { dark = \"Night Owl\", light = \"Day\" }").theme, Some(pair));
        let pair_error = error("theme", "a theme pair is { light = NAME, dark = NAME }");
        assert_eq!(errors("theme = { light = \"Day\" }"), std::slice::from_ref(&pair_error));
        assert_eq!(errors("theme = { light = \"Day\", dusk = \"Night\" }"), [pair_error]);
        assert_eq!(errors("theme = \"\""), [error("theme", "it must name a theme")]);
        assert_eq!(errors("theme = 3"), [error("theme", "it must name a theme, or a light and a dark one")]);
    }

    #[test]
    fn a_bundled_theme_sets_its_colors() {
        let dir = test_dir("test-theme-bundled");
        write(&dir, "config.toml", "theme = \"Tomorrow Night\"\n");
        let (c, d) = load_dir(&dir, false);
        assert!(d.is_empty(), "{d:?}");
        let s = &c.scheme;
        assert_eq!((s.background, s.foreground), (rgb(0x1d1f21), rgb(0xc5c8c6)));
        assert_eq!((s.palette[0], s.palette[8]), (rgb(0), rgb(0x4c4c4c)));
        assert_eq!(s.palette[16], theme::palette()[16]);
        assert_eq!(s.selection_background, Some(scheme::TerminalColor::Rgb(rgb(0x373b41))));
        // What it leaves out is tapust's.
        assert_eq!((s.search, s.ui), (Scheme::default().search, Scheme::default().ui));
    }

    // A name is looked for with each extension in turn, or as it is with
    // one, among the user's themes and then the bundled ones.
    #[test]
    fn the_users_themes_come_before_the_bundled_ones() {
        let dir = test_dir("test-theme-user");
        let background = |dir: &Path, theme: &str| {
            write(dir, "config.toml", &format!("theme = \"{theme}\"\n"));
            let (c, d) = load_dir(dir, false);
            assert!(d.is_empty(), "{d:?}");
            c.scheme.background
        };
        write(&dir, "themes/Tomorrow Night.yml", "background: \"#000001\"\n");
        assert_eq!(background(&dir, "Tomorrow Night"), rgb(0x000001));
        write(&dir, "themes/Tomorrow Night.yaml", "background: \"#000002\"\n");
        assert_eq!(background(&dir, "Tomorrow Night"), rgb(0x000002));
        write(&dir, "themes/Tomorrow Night.toml", "background = \"#000003\"\n");
        assert_eq!(background(&dir, "Tomorrow Night"), rgb(0x000003));
        assert_eq!(background(&dir, "Tomorrow Night.yml"), rgb(0x000001));
        write(&dir, "elsewhere.json", "{\"background\": \"#000004\"}");
        assert_eq!(background(&dir, &format!("{}/elsewhere.json", dir.display())), rgb(0x000004));
    }

    #[test]
    fn a_theme_pair_takes_the_desktops_side() {
        let dir = test_dir("test-theme-pair");
        write(&dir, "themes/Mine.jsonc", "{\n  // mine\n  \"background\": \"#000003\",\n}\n");
        write(&dir, "config.toml", "theme = { light = \"Mine\", dark = \"Tomorrow Night\" }\n");
        assert_eq!(load_dir(&dir, false).0.scheme.background, rgb(0x000003));
        let (c, d) = load_dir(&dir, true);
        assert!(d.is_empty(), "{d:?}");
        assert_eq!(c.scheme.background, rgb(0x1d1f21));
        assert!(c.theme.unwrap().conditional());
    }

    #[test]
    fn theme_errors() {
        let dir = test_dir("test-theme-errors");
        write(&dir, "config.toml", "theme = \"Missing\"\n[font]\nsize = 13\n");
        let (c, d) = load_dir(&dir, false);
        let (config, themes) = (dir.join("config.toml"), dir.join("themes"));
        let at = format!("{}: theme: theme \"Missing\" not found", config.display());
        assert_eq!(
            d,
            [
                format!("{at} in \"{}\" as a file ending in .toml, .yaml, .yml, .json, .jsonc", themes.display()),
                format!("{at} among the themes bundled with tapust"),
            ]
        );
        assert_eq!((c.font_size, c.scheme), (13.0, Scheme::default()));
        write(&dir, "config.toml", "theme = \"sub/Nope\"\n");
        let separator = "theme: theme \"sub/Nope\" cannot include path separators unless it is an absolute path";
        assert_eq!(load_dir(&dir, false).1, [format!("{}: {separator}", config.display())]);
        write(&dir, "config.toml", &format!("theme = \"{}/none.toml\"\n", dir.display()));
        let absent = format!("{}: theme: failed to load theme from the path", config.display());
        assert_eq!(load_dir(&dir, false).1, [format!("{absent} \"{}/none.toml\"", dir.display())]);
        write(&dir, "config.toml", &format!("theme = \"{}/none\"\n", dir.display()));
        let not_theme = format!("theme \"{}/none\" is not a theme file, which ends in .toml", dir.display());
        assert_eq!(load_dir(&dir, false).1, [format!("{}: theme: {not_theme}, .yaml, .yml, .json, .jsonc", config.display())]);
        // A theme file's own errors name it, its line and its column, and
        // leave tapust's colors.
        write(&dir, "themes/Bad.toml", "background = \"#010101\"\n[ui]\naccent = \"nope\"\n");
        write(&dir, "config.toml", "theme = \"Bad\"\n");
        let (c, d) = load_dir(&dir, false);
        assert_eq!(d, [format!("{}:3:10: invalid color \"nope\"", themes.join("Bad.toml").display())]);
        assert_eq!(c.scheme, Scheme::default());
    }
}
