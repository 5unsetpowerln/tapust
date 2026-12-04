//! ghostty's command palette (command_palette.zig): the commands a search
//! entry over a list filters, each row with its title, what it runs and its
//! key binding (the list itself is drawn by `ui`). The commands are
//! the terminal bindings (bindings.rs) with the keys the configuration binds
//! them to, the window's actions, the bindings of tmux's prefix table that
//! the model implements, shown as the configured prefix and then the key,
//! and ghostty's jump commands to every terminal.
//!
//! ghostty filters by a case-insensitive substring of the title or the action
//! and keeps its alphabetical order, so Enter, which runs the first row, runs
//! the alphabetically first match ("split" runs Focus Split: Down). Here every
//! word of the query has to match, in any order; a word matches as ghostty's
//! query does or as the starts of title words ("fsr" for Focus Split: Right),
//! and the matches are ranked so that "split" runs Split Down: a title that
//! starts with the word first, then the word as the starts of title words or
//! at the start of one, then inside the title, and last in the action.

use std::cmp::Ordering;

use mux::{KeyCode, Mods};

use crate::action::Action as A;
use crate::bindings::{Binding, FontSize, Scroll, char_label};
use crate::config::Config;
use Source::{Action, Bound, Prefix};

/// What an entry runs, on the pane that was active when the palette opened.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Run {
    /// A terminal binding, as its key runs it.
    Binding(Binding),
    /// The binding of tmux's prefix table for the key.
    Prefix(mux::Key),
    /// An action of the pane's surface, its window or the application.
    Action(A),
    /// ghostty's jump command: presents the surface with this id.
    Focus(u64),
    /// The tab overview's choice: selects the tab of this tmux window.
    Tab(u32),
    /// The binding of tmux's prefix table for the key (a new tab or a
    /// split), whose new pane starts this profile.
    Profile { key: mux::Key, profile: usize },
    /// The profile list's choice: the waiting pane starts this profile.
    ChooseProfile(usize),
}

pub struct Entry {
    pub title: String,
    /// ghostty shows it as the row's tooltip; here it is shown under the title.
    pub description: String,
    /// What the entry runs, shown under the title in monospace and matched
    /// as ghostty matches its action key: ghostty's action, tmux's command or
    /// the action; the directory of a jump command's terminal.
    pub action: String,
    /// The key binding as a label; a tmux binding is a sequence of
    /// the prefix and its key.
    pub accel: String,
    pub run: Run,
    /// ghostty's sort_key: jump commands with the same title in the order
    /// their surfaces were made.
    pub order: u64,
}

enum Source {
    /// A terminal binding, and ghostty's name for its action.
    Bound(Binding, &'static str),
    /// A key of tmux's prefix table.
    Prefix(mux::Key),
    /// An action and ghostty's name for it.
    Action(A, &'static str),
}

const fn key(code: KeyCode, ctrl: bool, meta: bool) -> mux::Key {
    mux::Key { code, mods: Mods { ctrl, meta, shift: false } }
}

/// A character typed with Shift if it is an uppercase one.
const fn plain(c: char) -> Source {
    Prefix(key(KeyCode::Char(c), false, false))
}

const fn ctrl(code: KeyCode) -> Source {
    Prefix(key(code, true, false))
}

const fn alt(c: char) -> Source {
    Prefix(key(KeyCode::Char(c), false, true))
}

const fn named(code: KeyCode) -> Source {
    Prefix(key(code, false, false))
}

/// Titles and descriptions follow ghostty's commands (command.zig) where
/// ghostty has the command, and its words for tmux's: a window is a tab,
/// a pane a split. Keys are tmux's, an uppercase letter typed with Shift.
const COMMANDS: &[(&str, &str, Source)] = &[
    (
        "Copy to Clipboard",
        "Copy the selected text to the clipboard in both plain and styled formats.",
        Bound(Binding::Copy, "copy_to_clipboard:mixed"),
    ),
    (
        "Paste from Clipboard",
        "Paste the contents of the main clipboard.",
        Bound(Binding::Paste { primary: false }, "paste_from_clipboard"),
    ),
    (
        "Paste from Selection",
        "Paste the contents of the selection clipboard.",
        Bound(Binding::Paste { primary: true }, "paste_from_selection"),
    ),
    ("Select All", "Select all text on the screen.", Bound(Binding::SelectAll, "select_all")),
    ("Start Search", "Start a search if one isn't already active.", Bound(Binding::StartSearch, "start_search")),
    ("Scroll Page Up", "Scroll the screen up by a page.", Bound(Binding::Scroll(Scroll::PageUp), "scroll_page_up")),
    (
        "Scroll Page Down",
        "Scroll the screen down by a page.",
        Bound(Binding::Scroll(Scroll::PageDown), "scroll_page_down"),
    ),
    ("Scroll to Top", "Scroll to the top of the scrollback.", Bound(Binding::Scroll(Scroll::Top), "scroll_to_top")),
    (
        "Scroll to Bottom",
        "Scroll to the bottom of the scrollback.",
        Bound(Binding::Scroll(Scroll::Bottom), "scroll_to_bottom"),
    ),
    (
        "Jump to Previous Prompt",
        "Scroll to the previous shell prompt.",
        Bound(Binding::Scroll(Scroll::Prompt(-1)), "jump_to_prompt:-1"),
    ),
    (
        "Jump to Next Prompt",
        "Scroll to the next shell prompt.",
        Bound(Binding::Scroll(Scroll::Prompt(1)), "jump_to_prompt:1"),
    ),
    (
        "Increase Font Size",
        "Increase the font size by 1 point.",
        Bound(Binding::FontSize(FontSize::Increase(1.0)), "increase_font_size:1"),
    ),
    (
        "Decrease Font Size",
        "Decrease the font size by 1 point.",
        Bound(Binding::FontSize(FontSize::Decrease(1.0)), "decrease_font_size:1"),
    ),
    (
        "Reset Font Size",
        "Reset the font size to the default.",
        Bound(Binding::FontSize(FontSize::Reset), "reset_font_size"),
    ),
    (
        "Open Config Using OS editor",
        "Open the config file with the OS's default editor.",
        Bound(Binding::OpenConfig { new_window: false }, "open_config:os_open"),
    ),
    (
        "Open Config in New Terminal Window",
        "Open the config file in a new window using $EDITOR or $VISUAL.",
        Bound(Binding::OpenConfig { new_window: true }, "open_config:new_window"),
    ),
    ("Reload Config", "Reload the config file.", Bound(Binding::ReloadConfig, "reload_config")),
    ("Clear Screen", "Clear the screen and scrollback.", Action(A::Clear, "clear_screen")),
    ("Reset Terminal", "Reset the terminal to a clean state.", Action(A::Reset, "reset")),
    (
        "Change Terminal Title\u{2026}",
        "Prompt for a new title for the current terminal.",
        Action(A::PromptSurfaceTitle, "prompt_surface_title"),
    ),
    (
        "Change Window Title\u{2026}",
        "Prompt for a new title for the current window.",
        Action(A::PromptWindowTitle, "prompt_window_title"),
    ),
    (
        "Notify on Next Command Finish",
        "Toggle ringing the bell when the next command in the current terminal finishes.",
        Action(A::NotifyOnNextCommandFinish, "notify_on_next_command_finish"),
    ),
    ("Split Left", "Split the terminal to the left.", Action(A::SplitLeft, "new_split:left")),
    ("Split Up", "Split the terminal up.", Action(A::SplitUp, "new_split:up")),
    ("New Window", "Open a new window.", Bound(Binding::NewWindow, "new_window")),
    ("Close Window", "Close the current window.", Action(A::CloseWindow, "close_window")),
    (
        "Toggle Fullscreen",
        "Toggle the fullscreen state of the current window.",
        Action(A::ToggleFullscreen, "toggle_fullscreen"),
    ),
    ("Toggle Tab Overview", "Toggle the tab overview.", Action(A::ToggleTabOverview, "toggle_tab_overview")),
    ("About tapust", "Show the version of tapust.", Action(A::About, "about")),
    ("Quit", "Quit the application.", Action(A::Quit, "quit")),
    ("Split Right", "Split the terminal to the right.", plain('|')),
    ("Split Down", "Split the terminal down.", plain('-')),
    ("Split Tab Right", "Add a terminal as tall as the tab at its right.", plain('\\')),
    ("Split Tab Down", "Add a terminal as wide as the tab at its bottom.", plain('_')),
    ("New Tab", "Open a new tab.", plain('c')),
    ("Close Terminal", "Close the current terminal, after asking.", plain('x')),
    ("Close Tab", "Close the current tab, after asking.", plain('&')),
    ("Change Tab Title\u{2026}", "Prompt for a new title for the current tab.", plain(',')),
    ("Rename Session\u{2026}", "Prompt for a new name for the session of the current window.", plain('$')),
    ("Focus Split: Left", "Focus the split to the left, if it exists.", named(KeyCode::Left)),
    ("Focus Split: Right", "Focus the split to the right, if it exists.", named(KeyCode::Right)),
    ("Focus Split: Up", "Focus the split above, if it exists.", named(KeyCode::Up)),
    ("Focus Split: Down", "Focus the split below, if it exists.", named(KeyCode::Down)),
    ("Focus Split: Next", "Focus the next split, if any.", plain('o')),
    ("Focus Split: Last Active", "Focus the split that was active before the current one.", plain(';')),
    ("Focus Tab: Next", "Focus the next tab.", plain('n')),
    ("Focus Tab: Previous", "Focus the previous tab.", plain('p')),
    ("Move Tab Left", "Move the current tab to the left.", plain('<')),
    ("Move Tab Right", "Move the current tab to the right.", plain('>')),
    ("Move Split to New Tab", "Move the current split into a tab of its own.", plain('!')),
    ("Toggle Split Zoom", "Toggle the zoom state of the current split.", plain('z')),
    ("Swap Split: Previous", "Swap the current split with the previous one.", plain('{')),
    ("Swap Split: Next", "Swap the current split with the next one.", plain('}')),
    ("Rotate Splits", "Move every split of the tab into the place of the one before it.", ctrl(KeyCode::Char('o'))),
    ("Rotate Splits in Reverse", "Move every split of the tab into the place of the one after it.", alt('o')),
    ("Resize Split: Left", "Move the divider next to the current split 5 cells to the left.", plain('H')),
    ("Resize Split: Down", "Move the divider next to the current split 5 cells down.", plain('J')),
    ("Resize Split: Up", "Move the divider next to the current split 5 cells up.", plain('K')),
    ("Resize Split: Right", "Move the divider next to the current split 5 cells to the right.", plain('L')),
    (
        "Resize Split: Left by One Cell",
        "Move the divider next to the current split a cell to the left.",
        ctrl(KeyCode::Left),
    ),
    (
        "Resize Split: Down by One Cell",
        "Move the divider next to the current split a cell down.",
        ctrl(KeyCode::Down),
    ),
    ("Resize Split: Up by One Cell", "Move the divider next to the current split a cell up.", ctrl(KeyCode::Up)),
    (
        "Resize Split: Right by One Cell",
        "Move the divider next to the current split a cell to the right.",
        ctrl(KeyCode::Right),
    ),
    ("Next Layout", "Arrange the splits in the next preset layout.", plain(' ')),
    ("Spread Splits Out Evenly", "Spread out the current split and the splits next to it evenly.", plain('E')),
    ("Select Layout: Even Horizontal", "Put the splits side by side, equally wide.", alt('1')),
    ("Select Layout: Even Vertical", "Stack the splits, equally tall.", alt('2')),
    (
        "Select Layout: Main Horizontal",
        "Put the first split large at the top and the others side by side below it.",
        alt('3'),
    ),
    (
        "Select Layout: Main Vertical",
        "Put the first split large at the left and stack the others at its right.",
        alt('4'),
    ),
    ("Select Layout: Tiled", "Spread the splits as evenly as possible in rows and columns.", alt('5')),
    (
        "Select Layout: Main Horizontal Mirrored",
        "Put the first split large at the bottom and the others side by side above it.",
        alt('6'),
    ),
    (
        "Select Layout: Main Vertical Mirrored",
        "Put the first split large at the right and stack the others at its left.",
        alt('7'),
    ),
    (
        "Enter Copy Mode",
        "Select and copy text of the terminal with the keyboard, as in tmux.",
        plain('['),
    ),
    ("Enter Copy Mode and Page Up", "Enter copy mode a page up the scrollback.", named(KeyCode::PageUp)),
    ("Paste from Buffer", "Paste the most recent buffer that copy mode copied.", plain(']')),
    // The description names the configured prefix.
    ("Send Prefix Key", "", ctrl(KeyCode::Char('b'))),
];

/// The palette's commands, each running what its key binding runs, with
/// the keys of `config` and the tmux `prefix`.
pub fn commands(config: &Config, prefix: Option<mux::Key>) -> Vec<Entry> {
    COMMANDS
        .iter()
        .map(|(title, description, source)| {
            let mut description = (*description).to_owned();
            let (action, accel, run) = match *source {
                Bound(binding, action) => {
                    let accel = config.keybind.trigger(binding).map(|t| t.label()).unwrap_or_default();
                    (action.to_owned(), accel, Run::Binding(binding))
                }
                Prefix(pressed) => {
                    let command = mux::prefix_command(pressed).expect("a binding of the prefix table");
                    let accel = prefix.map(|p| format!("{} {}", key_label(p), key_label(pressed)));
                    if command == "send-prefix" {
                        description = match prefix {
                            Some(prefix) => format!("Send {} to the program in the terminal.", key_label(prefix)),
                            None => "Send the prefix key to the program in the terminal.".to_owned(),
                        };
                    }
                    (command, accel.unwrap_or_default(), Run::Prefix(pressed))
                }
                Action(run, action) => (action.to_owned(), String::new(), Run::Action(run)),
            };
            Entry { title: (*title).to_owned(), description, action, accel, run, order: 0 }
        })
        .collect()
}

/// For each profile when there are two or more, as Windows Terminal's
/// command palette has them: a new tab, a split to the right and a split
/// down that start it.
pub fn profile_commands(profiles: &[crate::profiles::Profile]) -> Vec<Entry> {
    if profiles.len() < 2 {
        return Vec::new();
    }
    let places = [("New Tab", "Open a new tab with", 'c'), ("Split Right", "Split the terminal to the right with", '|'), (
        "Split Down",
        "Split the terminal down with",
        '-',
    )];
    let mut entries = Vec::new();
    for (profile, p) in profiles.iter().enumerate() {
        for (title, description, c) in places {
            entries.push(Entry {
                title: format!("{title}: {}", p.name),
                description: format!("{description} {}.", p.name),
                action: p.command_line(),
                accel: String::new(),
                run: Run::Profile { key: key(KeyCode::Char(c), false, false), profile },
                order: 0,
            });
        }
    }
    entries
}

/// The profile list: each profile, the first nine with Ctrl and their
/// number, as Windows Terminal's new tab menu shows them.
pub fn profile_choices(profiles: &[crate::profiles::Profile]) -> Vec<Entry> {
    profiles
        .iter()
        .enumerate()
        .map(|(i, p)| Entry {
            title: p.name.clone(),
            description: String::new(),
            action: p.command_line(),
            accel: if i < 9 { format!("Ctrl+{}", i + 1) } else { String::new() },
            run: Run::ChooseProfile(i),
            order: i as u64,
        })
        .collect()
}

/// tmux's key as a shortcut label, "Ctrl+B", "Shift+H".
pub fn key_label(key: mux::Key) -> String {
    let shift = key.mods.shift || matches!(key.code, KeyCode::Char(c) if c.is_uppercase());
    let mut label = String::new();
    for (held, name) in [(shift, "Shift+"), (key.mods.ctrl, "Ctrl+"), (key.mods.meta, "Alt+")] {
        if held {
            label.push_str(name);
        }
    }
    let name = match key.code {
        KeyCode::Char(c) => char_label(c),
        KeyCode::Enter => "Return".to_owned(),
        KeyCode::Escape => "Escape".to_owned(),
        KeyCode::Tab => "Tab".to_owned(),
        KeyCode::Backspace => "Backspace".to_owned(),
        KeyCode::Up => "Up".to_owned(),
        KeyCode::Down => "Down".to_owned(),
        KeyCode::Left => "Left".to_owned(),
        KeyCode::Right => "Right".to_owned(),
        KeyCode::Home => "Home".to_owned(),
        KeyCode::End => "End".to_owned(),
        KeyCode::PageUp => "PageUp".to_owned(),
        KeyCode::PageDown => "PageDown".to_owned(),
        KeyCode::Insert => "Insert".to_owned(),
        KeyCode::Delete => "Delete".to_owned(),
        KeyCode::F(n) => format!("F{n}"),
    };
    label + &name
}

/// ghostty's jump command for a terminal: its title, and as its directory
/// the one its program reported unless the title shows it.
pub fn focus(id: u64, title: &str, pwd: Option<&str>) -> Entry {
    let title = if title.is_empty() { "Untitled" } else { title };
    let pwd = pwd.filter(|pwd| !title.contains(pwd)).unwrap_or_default();
    Entry {
        title: format!("Focus: {title}"),
        description: pwd.to_owned(),
        action: pwd.to_owned(),
        accel: String::new(),
        run: Run::Focus(id),
        order: id,
    }
}

/// ghostty's compareCommands: by title ignoring case with a colon before a
/// space ("Focus:" before "Focus Split"), then jump commands by surface.
pub fn compare(a: &Entry, b: &Entry) -> Ordering {
    fn key(e: &Entry) -> impl Iterator<Item = char> + '_ {
        e.title.chars().map(|c| if c == ':' { '\t' } else { c.to_ascii_lowercase() })
    }
    key(a).cmp(key(b)).then(a.order.cmp(&b.order))
}

/// The entries that match `query`, best first and in their order among
/// equals; all of them for an empty query.
pub fn filter(entries: &[Entry], query: &str) -> Vec<usize> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let mut ranked: Vec<(u32, usize)> =
        entries.iter().enumerate().filter_map(|(i, e)| Some((rank(e, &words)?, i))).collect();
    ranked.sort_unstable();
    ranked.into_iter().map(|(_, i)| i).collect()
}

/// How well an entry matches every word of the query, lower is better.
fn rank(entry: &Entry, query: &[String]) -> Option<u32> {
    let title = entry.title.to_lowercase();
    let action = entry.action.to_lowercase();
    let words: Vec<Vec<char>> =
        title.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(|w| w.chars().collect()).collect();
    query.iter().map(|word| word_rank(&title, &words, &action, word)).sum()
}

/// 0: the title starts with `word`; 1: `word` is the starts of title words
/// from the first; 2: it is a whole title word; 3: a title word starts with
/// it; 4: it is the starts of later title words; 5: it is inside the title;
/// 6: inside the action. A whole word comes before the words it starts, so
/// that "new window" runs New Window before New Tab: Windows PowerShell.
fn word_rank(title: &str, words: &[Vec<char>], action: &str, word: &str) -> Option<u32> {
    let at_word = |at: usize| title[..at].chars().next_back().is_none_or(|c| !c.is_alphanumeric());
    let ends_word = |end: usize| title[end..].chars().next().is_none_or(|c| !c.is_alphanumeric());
    let inside = (0..title.len())
        .filter(|&at| title.is_char_boundary(at) && title[at..].starts_with(word))
        .map(|at| match at {
            0 => 0,
            _ if at_word(at) && ends_word(at + word.len()) => 2,
            _ if at_word(at) => 3,
            _ => 5,
        })
        .min();
    let chars: Vec<char> = word.chars().collect();
    let starts = words.split_first().and_then(|(first, rest)| {
        let from_first = (1..=common_prefix(first, &chars)).any(|n| word_starts(&chars[n..], rest));
        if from_first { Some(1) } else { word_starts(&chars, words).then_some(4) }
    });
    [inside, starts, action.contains(word).then_some(6)].into_iter().flatten().min()
}

fn common_prefix(a: &[char], b: &[char]) -> usize {
    a.iter().zip(b).take_while(|(x, y)| x == y).count()
}

/// Whether `chars` is made of the starts of some of `words` in their order,
/// each at least a character ("splri" of split and right).
fn word_starts(chars: &[char], words: &[Vec<char>]) -> bool {
    // matched[n]: the first n characters are starts of the words seen so far.
    let mut matched = vec![false; chars.len() + 1];
    matched[0] = true;
    for word in words {
        // Downwards, so that a word extends only matches of earlier words.
        for n in (0..chars.len()).rev() {
            if matched[n] {
                for taken in 1..=common_prefix(word, &chars[n..]) {
                    matched[n + taken] = true;
                }
            }
        }
    }
    matched[chars.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use mux::{KeyCode, Mods};

    fn commands() -> Vec<Entry> {
        super::commands(&Config::default(), Some(mux::DEFAULT_PREFIX))
    }

    fn sorted(mut entries: Vec<Entry>) -> Vec<Entry> {
        entries.sort_by(compare);
        entries
    }

    fn profile(name: &str, line: &str) -> crate::profiles::Profile {
        crate::profiles::Profile { name: name.into(), program: crate::pty::Program::ShellCommand(line.into()), wsl: None, icon: None }
    }

    // Each profile gets a new tab, a split to the right and a split down
    // once there are two, which run the prefix table's keys for them.
    #[test]
    fn two_profiles_or_more_get_new_tabs_and_splits() {
        assert!(profile_commands(&[profile("One", "one")]).is_empty());
        let entries = profile_commands(&[profile("One", "one"), profile("Two", "two.exe -x")]);
        let titles: Vec<&str> = entries.iter().map(|e| e.title.as_str()).collect();
        assert_eq!(
            titles,
            ["New Tab: One", "Split Right: One", "Split Down: One", "New Tab: Two", "Split Right: Two", "Split Down: Two"]
        );
        let plain = |c| mux::Key { code: KeyCode::Char(c), mods: Mods::default() };
        assert_eq!(entries[4].run, Run::Profile { key: plain('|'), profile: 1 });
        assert_eq!(entries[5].run, Run::Profile { key: plain('-'), profile: 1 });
        assert_eq!(entries[3].action, "two.exe -x");
    }

    // A whole word ranks before a word it starts: "new window" runs New
    // Window, not New Tab: Windows PowerShell, and New Window shows its key.
    #[test]
    fn a_whole_word_ranks_before_the_words_it_starts() {
        let mut entries = commands();
        entries.extend(profile_commands(&[profile("Windows PowerShell", "powershell.exe"), profile("Cmd", "cmd.exe")]));
        let entries = sorted(entries);
        assert_eq!(titles(&entries, "new window")[0], "New Window");
        assert_eq!(titles(&entries, "new windows")[0], "New Tab: Windows PowerShell");
        assert_eq!(entry("New Window").accel, "Shift+Ctrl+N");
    }

    // The list numbers the first nine profiles for Ctrl and the number.
    #[test]
    fn the_profile_list_numbers_nine_profiles() {
        let profiles: Vec<_> = (1..=10).map(|i| profile(&format!("P{i}"), "x")).collect();
        let entries = profile_choices(&profiles);
        assert_eq!((entries[0].accel.as_str(), entries[8].accel.as_str(), entries[9].accel.as_str()), ("Ctrl+1", "Ctrl+9", ""));
        assert_eq!(entries[9].run, Run::ChooseProfile(9));
    }

    fn titles(entries: &[Entry], query: &str) -> Vec<String> {
        filter(entries, query).into_iter().map(|i| entries[i].title.clone()).collect()
    }

    fn entry(title: &str) -> Entry {
        commands().into_iter().find(|e| e.title == title).unwrap_or_else(|| panic!("{title}"))
    }

    #[test]
    fn no_two_entries_share_a_title_or_what_they_run() {
        let entries = commands();
        for (i, a) in entries.iter().enumerate() {
            for b in &entries[i + 1..] {
                assert_ne!(a.title, b.title);
                assert_ne!(a.run, b.run, "{} and {}", a.title, b.title);
                assert_ne!(a.action, b.action, "{} and {}", a.title, b.title);
            }
        }
    }

    #[test]
    fn every_terminal_binding_has_an_entry_but_the_palette_itself() {
        let bound: Vec<Binding> = commands()
            .iter()
            .filter_map(|e| match e.run {
                Run::Binding(binding) => Some(binding),
                _ => None,
            })
            .collect();
        let scrolls =
            [Scroll::PageUp, Scroll::PageDown, Scroll::Top, Scroll::Bottom, Scroll::Prompt(-1), Scroll::Prompt(1)];
        let sizes = [FontSize::Increase(1.0), FontSize::Decrease(1.0), FontSize::Reset];
        let all = [
            Binding::StartSearch,
            Binding::Copy,
            Binding::Paste { primary: false },
            Binding::Paste { primary: true },
            Binding::SelectAll,
            Binding::OpenConfig { new_window: false },
            Binding::OpenConfig { new_window: true },
            Binding::ReloadConfig,
        ]
        .into_iter()
        .chain(scrolls.map(Binding::Scroll))
        .chain(sizes.map(Binding::FontSize));
        for binding in all {
            assert!(bound.contains(&binding), "{binding:?}");
        }
        assert!(!bound.contains(&Binding::ToggleCommandPalette));
    }

    /// Every command of the prefix table the model implements is an entry,
    /// but select-window by index, which ghostty leaves out (goto_tab) for
    /// the jump commands, and the alert windows the model never has.
    #[test]
    fn every_implemented_prefix_binding_has_an_entry() {
        let shown: Vec<String> = commands().into_iter().map(|e| e.action).collect();
        let mut keys = Vec::new();
        for (ctrl, meta, shift) in (0..8).map(|m| (m & 1 != 0, m & 2 != 0, m & 4 != 0)) {
            let mods = Mods { ctrl, meta, shift };
            if !shift {
                keys.extend((' '..='~').map(|c| mux::Key { code: KeyCode::Char(c), mods }));
            }
            let codes = [KeyCode::Up, KeyCode::Down, KeyCode::Left, KeyCode::Right, KeyCode::PageUp, KeyCode::PageDown];
            let more = [KeyCode::Home, KeyCode::End, KeyCode::Insert, KeyCode::Delete, KeyCode::Enter, KeyCode::Tab];
            keys.extend(codes.into_iter().chain(more).map(|code| mux::Key { code, mods }));
        }
        let mut found = 0;
        for key in keys {
            let Some(command) = mux::prefix_command(key) else { continue };
            found += 1;
            if command.starts_with("select-window -t :=") || command.ends_with("-window -a") {
                continue;
            }
            assert!(shown.contains(&command), "{key:?}: {command}");
        }
        assert!(found > 50, "{found}");
    }

    #[test]
    fn prefix_entries_run_the_key_a_press_gives() {
        let press = crate::bindings::tests::press(crate::bindings::tests::ch("b"), winit::keyboard::ModifiersState::CONTROL);
        assert_eq!(crate::input::from_press(&press).unwrap().0, mux::DEFAULT_PREFIX);
        let char_key = |c| Run::Prefix(mux::Key { code: KeyCode::Char(c), mods: Mods::default() });
        assert_eq!(entry("Split Right").run, char_key('|'));
        assert_eq!(entry("Resize Split: Left").run, char_key('H'));
        assert_eq!(entry("Copy to Clipboard").run, Run::Binding(Binding::Copy));
        assert_eq!(entry("Quit").run, Run::Action(A::Quit));
    }

    #[test]
    fn bindings_show_as_labels_and_prefix_bindings_as_sequences() {
        assert_eq!(entry("Copy to Clipboard").accel, "Shift+Ctrl+C");
        assert_eq!(entry("Increase Font Size").accel, "Ctrl++");
        assert_eq!(entry("Paste from Selection").accel, "Shift+Insert");
        assert_eq!(entry("Split Right").accel, "Ctrl+B |");
        assert_eq!(entry("Resize Split: Left").accel, "Ctrl+B Shift+H");
        assert_eq!(entry("Resize Split: Left by One Cell").accel, "Ctrl+B Ctrl+Left");
        assert_eq!(entry("Select Layout: Tiled").accel, "Ctrl+B Alt+5");
        assert_eq!(entry("Send Prefix Key").accel, "Ctrl+B Ctrl+B");
        assert_eq!(entry("Quit").accel, "");
        assert_eq!(entry("Reload Config").accel, "Shift+Ctrl+,");
        assert_eq!(entry("Open Config Using OS editor").accel, "Ctrl+,");
        assert_eq!(entry("Open Config in New Terminal Window").accel, "");
        assert_eq!(entry("Split Right").action, "split-window -h -c \"#{pane_current_path}\"");
        assert_eq!(entry("Send Prefix Key").description, "Send Ctrl+B to the program in the terminal.");
    }

    #[test]
    fn labels_follow_the_keybinds_and_the_prefix() {
        let mut config = Config::default();
        config.keybind.parse("ctrl+alt+c=copy_to_clipboard").unwrap();
        config.keybind.parse("ctrl+shift+v=unbind").unwrap();
        config.keybind.parse("paste=unbind").unwrap();
        let prefix = mux::parse_key("C-a").unwrap();
        let entries = super::commands(&config, prefix);
        let find = |title: &str| entries.iter().find(|e| e.title == title).unwrap();
        assert_eq!(find("Copy to Clipboard").accel, "Ctrl+Alt+C");
        assert_eq!(find("Paste from Clipboard").accel, "");
        assert_eq!(find("Split Right").accel, "Ctrl+A |");
        assert_eq!(find("Send Prefix Key").accel, "Ctrl+A Ctrl+B");
        assert_eq!(find("Send Prefix Key").description, "Send Ctrl+A to the program in the terminal.");
        let entries = super::commands(&config, mux::parse_key("M-F2").unwrap());
        let find = |title: &str| entries.iter().find(|e| e.title == title).unwrap().accel.clone();
        assert_eq!(find("Split Right"), "Alt+F2 |");
        let entries = super::commands(&config, None);
        assert_eq!(entries.iter().find(|e| e.title == "Split Right").unwrap().accel, "");
    }

    #[test]
    fn an_empty_query_lists_all_in_ghosttys_order() {
        let mut entries = commands();
        entries.extend([focus(7, "vim", None), focus(3, "vim", Some("/tmp")), focus(5, "", None)]);
        let entries = sorted(entries);
        let all = titles(&entries, " ");
        assert_eq!(all.len(), entries.len());
        let lower: Vec<String> = all.iter().map(|t| t.to_lowercase().replace(':', "\t")).collect();
        assert!(lower.is_sorted());
        let at = |title: &str| all.iter().position(|t| t == title).unwrap();
        assert!(at("Focus: vim") < at("Focus Split: Down"));
        assert!(at("Focus: Untitled") < at("Focus: vim"));
        let vims: Vec<u64> = filter(&entries, "focus: vim").into_iter().map(|i| entries[i].order).collect();
        assert_eq!(vims, [3, 7]);
    }

    #[test]
    fn a_jump_shows_the_directory_its_title_does_not() {
        assert_eq!(focus(1, "vim", Some("/tmp")).action, "/tmp");
        assert_eq!(focus(1, "/tmp", Some("/tmp")).action, "");
        assert_eq!(focus(1, "", Some("/tmp")).title, "Focus: Untitled");
    }

    #[test]
    fn matches_ignore_case_and_rank_title_starts_first() {
        let entries = sorted(commands());
        let found = titles(&entries, "SPLIT");
        let first = ["Split Down", "Split Left", "Split Right", "Split Tab Down", "Split Tab Right", "Split Up"];
        assert_eq!(found[..6], first);
        assert_eq!(found[6], "Focus Split: Down");
        for i in filter(&entries, "split") {
            let e = &entries[i];
            assert!(e.title.to_lowercase().contains("split") || e.action.contains("split"), "{}", e.title);
        }
        assert!(filter(&entries, "Xyzzy").is_empty());
    }

    #[test]
    fn words_match_in_any_order_and_as_starts_of_title_words() {
        let entries = sorted(commands());
        assert_eq!(titles(&entries, "right focus")[0], "Focus Split: Right");
        assert_eq!(titles(&entries, "fsr")[0], "Focus Split: Right");
        assert_eq!(titles(&entries, "sr")[0], "Split Right");
        assert_eq!(titles(&entries, "incfont")[0], "Increase Font Size");
        // Not a subsequence: "ft" is no start of a word of Increase Font Size.
        assert!(!titles(&entries, "ft").contains(&"Increase Font Size".to_owned()));
    }

    #[test]
    fn actions_match_after_titles() {
        let entries = sorted(commands());
        assert_eq!(titles(&entries, "kill-pane"), ["Close Terminal"]);
        assert_eq!(titles(&entries, "new_split"), ["Split Left", "Split Up"]);
        // Equal ranks keep the alphabetical order.
        assert_eq!(titles(&entries, "select-layout")[0], "Select Layout: Even Horizontal");
    }

    #[test]
    fn word_starts_take_each_word_once_in_order() {
        let words: Vec<Vec<char>> = ["focus", "split", "right"].iter().map(|w| w.chars().collect()).collect();
        let starts = |s: &str| word_starts(&s.chars().collect::<Vec<_>>(), &words);
        assert!(starts("fsr"));
        assert!(starts("focspr"));
        assert!(starts("sr"));
        assert!(!starts("rs"));
        assert!(!starts("ff"));
        assert!(!starts("fx"));
    }
}
