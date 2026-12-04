//! The terminal-level key bindings: ghostty's `keybind` option for the
//! actions tapust has, with ghostty's defaults on Linux (Config.zig); how a
//! key press finds its binding (Binding.Set.getEvent); and how the scrolling
//! and font size bindings change the view.

use term::{PromptMark, Terminal};
use winit::event::KeyEvent;
use winit::keyboard::{Key, KeyCode, KeyLocation, ModifiersState as M, NamedKey};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;

use crate::selection;
use Physical::{Code, Named, Pad, PadBegin, PadChar};

/// The font size never goes below this, nor above the size whose glyphs
/// still fit the renderer's fixed glyph atlas in useful numbers.
pub const MIN_POINTS: f32 = 4.0;
pub const MAX_POINTS: f32 = 72.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Binding {
    StartSearch,
    /// copy_to_clipboard (mixed).
    Copy,
    /// paste_from_clipboard, or paste_from_selection when `primary`.
    Paste { primary: bool },
    Scroll(Scroll),
    SelectAll,
    FontSize(FontSize),
    ToggleCommandPalette,
    /// open_config: os_open, or new_window.
    OpenConfig { new_window: bool },
    /// new_window: a new window with a new session.
    NewWindow,
    ReloadConfig,
    /// previous_tab, or next_tab when `next`.
    Tab { next: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scroll {
    PageUp,
    PageDown,
    Top,
    Bottom,
    /// jump_to_prompt: that many prompts down (negative: up).
    Prompt(i16),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FontSize {
    Increase(f32),
    Decrease(f32),
    Reset,
}

/// A binding with ghostty's flags for it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bound {
    pub binding: Binding,
    /// `performable:`: a binding that cannot be performed is no binding,
    /// and the key goes on to the program.
    pub performable: bool,
    /// Without `unconsumed:`, the key goes no further.
    pub consumed: bool,
}

/// The modifiers of a binding, which are all the modifiers a press has:
/// Caps Lock and Num Lock are none.
const BINDING_MODS: M = M::CONTROL.union(M::SHIFT).union(M::ALT).union(M::SUPER);

/// A key press as the bindings see it.
#[derive(Clone, Debug, PartialEq)]
pub struct Press {
    /// The key the layout gives with Shift applied (`|`, `H`), not Ctrl.
    pub key: Key,
    /// The physical key, which the writing system keys bind by.
    pub code: Option<KeyCode>,
    pub location: KeyLocation,
    pub mods: M,
    /// The modifiers the layout used to make `key` (Shift for `+`).
    pub consumed: M,
    /// The character of the key in the current layout without modifiers
    /// (ghostty's unshifted_codepoint).
    pub unshifted: Option<char>,
}

/// The one character of a key, if it is one; Space is one.
pub fn key_char(key: &Key) -> Option<char> {
    match key {
        Key::Character(s) => {
            let mut chars = s.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => Some(c),
                _ => None,
            }
        }
        Key::Named(NamedKey::Space) => Some(' '),
        _ => None,
    }
}

impl Press {
    /// The press of `event` with the modifiers `mods` held.
    pub fn new(event: &KeyEvent, mods: M) -> Press {
        let code = match event.physical_key {
            winit::keyboard::PhysicalKey::Code(code) => Some(code),
            winit::keyboard::PhysicalKey::Unidentified(_) => None,
        };
        let unshifted = key_char(&event.key_without_modifiers());
        let typed = key_char(&event.logical_key);
        // Shift made the character when it differs from the key's own.
        let shifted = mods.shift_key() && typed.is_some() && typed != unshifted;
        let consumed = if shifted { M::SHIFT } else { M::empty() };
        Press { key: event.logical_key.clone(), code, location: event.location, mods: mods & BINDING_MODS, consumed, unshifted }
    }

    /// The character the key types, if it is one and not a control character.
    pub fn char(&self) -> Option<char> {
        key_char(&self.key).filter(|c| !c.is_control())
    }

    fn numpad(&self) -> bool {
        self.location == KeyLocation::Numpad
    }
}

/// How a physical key is recognized: the writing system keys by their
/// physical code (with their US character), the others by the key the
/// layout gives, on the keypad or not.
#[derive(Clone, Copy, Debug)]
enum Physical {
    Code(KeyCode, char),
    Named(NamedKey),
    Pad(NamedKey),
    PadChar(char),
    /// The keypad's 5 without Num Lock, which winit names no key.
    PadBegin,
}

impl Physical {
    fn matches(self, press: &Press) -> bool {
        match self {
            Code(code, _) => press.code == Some(code),
            Named(named) => press.key == Key::Named(named) && !press.numpad(),
            Pad(named) => press.key == Key::Named(named) && press.numpad(),
            PadChar(c) => press.numpad() && key_char(&press.key) == Some(c),
            PadBegin => press.code == Some(KeyCode::Numpad5) && key_char(&press.key).is_none(),
        }
    }

    /// The key's name in a shortcut label.
    fn label(self) -> String {
        match self {
            Code(_, us) => us.to_uppercase().collect(),
            Named(named) => named_label(named),
            Pad(named) => format!("KP {}", named_label(named)),
            PadChar(c) => format!("KP {c}"),
            PadBegin => "KP Begin".to_owned(),
        }
    }
}

/// A named key as a shortcut label shows it.
pub fn named_label(named: NamedKey) -> String {
    match named {
        NamedKey::ArrowUp => "Up".to_owned(),
        NamedKey::ArrowDown => "Down".to_owned(),
        NamedKey::ArrowLeft => "Left".to_owned(),
        NamedKey::ArrowRight => "Right".to_owned(),
        NamedKey::Enter => "Return".to_owned(),
        NamedKey::ContextMenu => "Menu".to_owned(),
        other => format!("{other:?}"),
    }
}

/// ghostty's physical keys (input/key.zig, W3C code names in snake case).
#[rustfmt::skip]
const PHYSICAL: &[(&str, Physical)] = &[
    ("backquote", Code(KeyCode::Backquote, '`')), ("backslash", Code(KeyCode::Backslash, '\\')),
    ("bracket_left", Code(KeyCode::BracketLeft, '[')), ("bracket_right", Code(KeyCode::BracketRight, ']')),
    ("comma", Code(KeyCode::Comma, ',')), ("digit_0", Code(KeyCode::Digit0, '0')),
    ("digit_1", Code(KeyCode::Digit1, '1')), ("digit_2", Code(KeyCode::Digit2, '2')), ("digit_3", Code(KeyCode::Digit3, '3')),
    ("digit_4", Code(KeyCode::Digit4, '4')), ("digit_5", Code(KeyCode::Digit5, '5')), ("digit_6", Code(KeyCode::Digit6, '6')),
    ("digit_7", Code(KeyCode::Digit7, '7')), ("digit_8", Code(KeyCode::Digit8, '8')), ("digit_9", Code(KeyCode::Digit9, '9')),
    ("equal", Code(KeyCode::Equal, '=')), ("intl_backslash", Code(KeyCode::IntlBackslash, '<')),
    ("intl_ro", Code(KeyCode::IntlRo, '\\')), ("intl_yen", Code(KeyCode::IntlYen, '\u{a5}')),
    ("key_a", Code(KeyCode::KeyA, 'a')), ("key_b", Code(KeyCode::KeyB, 'b')), ("key_c", Code(KeyCode::KeyC, 'c')),
    ("key_d", Code(KeyCode::KeyD, 'd')), ("key_e", Code(KeyCode::KeyE, 'e')), ("key_f", Code(KeyCode::KeyF, 'f')),
    ("key_g", Code(KeyCode::KeyG, 'g')), ("key_h", Code(KeyCode::KeyH, 'h')), ("key_i", Code(KeyCode::KeyI, 'i')),
    ("key_j", Code(KeyCode::KeyJ, 'j')), ("key_k", Code(KeyCode::KeyK, 'k')), ("key_l", Code(KeyCode::KeyL, 'l')),
    ("key_m", Code(KeyCode::KeyM, 'm')), ("key_n", Code(KeyCode::KeyN, 'n')), ("key_o", Code(KeyCode::KeyO, 'o')),
    ("key_p", Code(KeyCode::KeyP, 'p')), ("key_q", Code(KeyCode::KeyQ, 'q')), ("key_r", Code(KeyCode::KeyR, 'r')),
    ("key_s", Code(KeyCode::KeyS, 's')), ("key_t", Code(KeyCode::KeyT, 't')), ("key_u", Code(KeyCode::KeyU, 'u')),
    ("key_v", Code(KeyCode::KeyV, 'v')), ("key_w", Code(KeyCode::KeyW, 'w')), ("key_x", Code(KeyCode::KeyX, 'x')),
    ("key_y", Code(KeyCode::KeyY, 'y')), ("key_z", Code(KeyCode::KeyZ, 'z')), ("minus", Code(KeyCode::Minus, '-')),
    ("period", Code(KeyCode::Period, '.')), ("quote", Code(KeyCode::Quote, '\'')),
    ("semicolon", Code(KeyCode::Semicolon, ';')), ("slash", Code(KeyCode::Slash, '/')),
    ("backspace", Named(NamedKey::Backspace)), ("caps_lock", Named(NamedKey::CapsLock)),
    ("context_menu", Named(NamedKey::ContextMenu)), ("enter", Named(NamedKey::Enter)), ("space", Named(NamedKey::Space)),
    ("tab", Named(NamedKey::Tab)), ("delete", Named(NamedKey::Delete)), ("end", Named(NamedKey::End)),
    ("help", Named(NamedKey::Help)), ("home", Named(NamedKey::Home)), ("insert", Named(NamedKey::Insert)),
    ("page_down", Named(NamedKey::PageDown)), ("page_up", Named(NamedKey::PageUp)),
    ("arrow_down", Named(NamedKey::ArrowDown)), ("arrow_left", Named(NamedKey::ArrowLeft)),
    ("arrow_right", Named(NamedKey::ArrowRight)), ("arrow_up", Named(NamedKey::ArrowUp)),
    ("num_lock", Named(NamedKey::NumLock)),
    ("numpad_0", PadChar('0')), ("numpad_1", PadChar('1')), ("numpad_2", PadChar('2')), ("numpad_3", PadChar('3')),
    ("numpad_4", PadChar('4')), ("numpad_5", PadChar('5')), ("numpad_6", PadChar('6')), ("numpad_7", PadChar('7')),
    ("numpad_8", PadChar('8')), ("numpad_9", PadChar('9')), ("numpad_add", PadChar('+')),
    ("numpad_decimal", PadChar('.')), ("numpad_divide", PadChar('/')), ("numpad_enter", Pad(NamedKey::Enter)),
    ("numpad_equal", PadChar('=')), ("numpad_multiply", PadChar('*')), ("numpad_subtract", PadChar('-')),
    ("numpad_separator", PadChar(',')), ("numpad_up", Pad(NamedKey::ArrowUp)),
    ("numpad_down", Pad(NamedKey::ArrowDown)), ("numpad_right", Pad(NamedKey::ArrowRight)),
    ("numpad_left", Pad(NamedKey::ArrowLeft)), ("numpad_begin", PadBegin),
    ("numpad_home", Pad(NamedKey::Home)), ("numpad_end", Pad(NamedKey::End)),
    ("numpad_insert", Pad(NamedKey::Insert)), ("numpad_delete", Pad(NamedKey::Delete)),
    ("numpad_page_up", Pad(NamedKey::PageUp)), ("numpad_page_down", Pad(NamedKey::PageDown)),
    ("escape", Named(NamedKey::Escape)), ("f1", Named(NamedKey::F1)), ("f2", Named(NamedKey::F2)),
    ("f3", Named(NamedKey::F3)), ("f4", Named(NamedKey::F4)), ("f5", Named(NamedKey::F5)), ("f6", Named(NamedKey::F6)),
    ("f7", Named(NamedKey::F7)), ("f8", Named(NamedKey::F8)), ("f9", Named(NamedKey::F9)), ("f10", Named(NamedKey::F10)),
    ("f11", Named(NamedKey::F11)), ("f12", Named(NamedKey::F12)), ("f13", Named(NamedKey::F13)),
    ("f14", Named(NamedKey::F14)), ("f15", Named(NamedKey::F15)), ("f16", Named(NamedKey::F16)),
    ("f17", Named(NamedKey::F17)), ("f18", Named(NamedKey::F18)), ("f19", Named(NamedKey::F19)),
    ("f20", Named(NamedKey::F20)), ("f21", Named(NamedKey::F21)), ("f22", Named(NamedKey::F22)),
    ("f23", Named(NamedKey::F23)), ("f24", Named(NamedKey::F24)), ("f25", Named(NamedKey::F25)),
    ("print_screen", Named(NamedKey::PrintScreen)), ("scroll_lock", Named(NamedKey::ScrollLock)),
    ("pause", Named(NamedKey::Pause)), ("copy", Named(NamedKey::Copy)), ("cut", Named(NamedKey::Cut)),
    ("paste", Named(NamedKey::Paste)),
];

/// ghostty 1.1's key names that still work (backwards_compatible_keys).
#[rustfmt::skip]
const OLD_NAMES: &[(&str, &str)] = &[
    ("grave_accent", "backquote"), ("left_bracket", "bracket_left"), ("right_bracket", "bracket_right"),
    ("up", "arrow_up"), ("down", "arrow_down"), ("left", "arrow_left"), ("right", "arrow_right"),
    ("kp_0", "numpad_0"), ("kp_1", "numpad_1"), ("kp_2", "numpad_2"), ("kp_3", "numpad_3"), ("kp_4", "numpad_4"),
    ("kp_5", "numpad_5"), ("kp_6", "numpad_6"), ("kp_7", "numpad_7"), ("kp_8", "numpad_8"), ("kp_9", "numpad_9"),
    ("kp_add", "numpad_add"), ("kp_subtract", "numpad_subtract"), ("kp_multiply", "numpad_multiply"),
    ("kp_divide", "numpad_divide"), ("kp_decimal", "numpad_decimal"), ("kp_enter", "numpad_enter"),
    ("kp_equal", "numpad_equal"), ("kp_separator", "numpad_separator"), ("kp_left", "numpad_left"),
    ("kp_right", "numpad_right"), ("kp_up", "numpad_up"), ("kp_down", "numpad_down"),
    ("kp_page_up", "numpad_page_up"), ("kp_page_down", "numpad_page_down"), ("kp_home", "numpad_home"),
    ("kp_end", "numpad_end"), ("kp_insert", "numpad_insert"), ("kp_delete", "numpad_delete"),
];
const OLD_CHARS: &[(&str, char)] = &[
    ("zero", '0'), ("one", '1'), ("two", '2'), ("three", '3'), ("four", '4'), ("five", '5'), ("six", '6'),
    ("seven", '7'), ("eight", '8'), ("nine", '9'), ("plus", '+'), ("apostrophe", '\''),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TriggerKey {
    /// A character, case folded, matched with what the key types.
    Char(char),
    /// An index into PHYSICAL.
    Physical(usize),
}

/// ghostty's Trigger: modifiers and a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Trigger {
    mods: M,
    key: TriggerKey,
}

/// ghostty compares characters case folded.
fn fold(c: char) -> char {
    let mut lower = c.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(l), None) => l,
        _ => c,
    }
}

fn physical(name: &str) -> Option<usize> {
    PHYSICAL.iter().position(|(n, _)| *n == name)
}

/// ghostty's Key.fromW3C: `KeyA`, `ArrowUp` or `F1` as `key_a`, `arrow_up`, `f1`.
fn from_w3c(code: &str) -> Option<usize> {
    if let Some(i) = physical(&code.to_ascii_lowercase()) {
        return Some(i);
    }
    let mut name = String::new();
    for (i, c) in code.chars().enumerate() {
        match c {
            'a'..='z' => name.push(c),
            'A'..='Z' | '0'..='9' => {
                if i > 0 {
                    name.push('_');
                }
                name.push(c.to_ascii_lowercase());
            }
            _ => return None,
        }
    }
    physical(&name)
}

/// Modifiers as a shortcut label starts with them, "Shift+Ctrl+".
pub fn mods_label(mods: M) -> String {
    let names = [(M::SHIFT, "Shift+"), (M::CONTROL, "Ctrl+"), (M::ALT, "Alt+"), (M::SUPER, "Super+")];
    names.iter().filter(|(m, _)| mods.contains(*m)).map(|(_, name)| *name).collect()
}

/// A character as a shortcut label names it.
pub fn char_label(c: char) -> String {
    match c {
        ' ' => "Space".to_owned(),
        c => c.to_uppercase().collect(),
    }
}

impl Trigger {
    /// ghostty's Trigger.parse: `+`-separated modifiers (or their aliases)
    /// and one key, a physical key's name or a character; `+` alone (an
    /// empty part) is the plus key.
    fn parse(input: &str) -> Option<Trigger> {
        let (mut mods, mut key) = (M::empty(), None);
        let mut rest = input;
        while !rest.is_empty() {
            let part;
            (part, rest) = rest.split_once('+').unwrap_or((rest, ""));
            let modifier = match part {
                "shift" => Some(M::SHIFT),
                "ctrl" | "control" => Some(M::CONTROL),
                "alt" | "opt" | "option" => Some(M::ALT),
                "super" | "cmd" | "command" => Some(M::SUPER),
                _ => None,
            };
            if let Some(m) = modifier {
                if mods.contains(m) {
                    return None;
                }
                mods |= m;
                continue;
            }
            if key.is_some() {
                return None;
            }
            let mut chars = part.chars();
            key = Some(match (chars.next(), chars.next()) {
                (None, _) => TriggerKey::Char('+'),
                _ if physical(part).is_some() => TriggerKey::Physical(physical(part)?),
                (Some(c), None) => TriggerKey::Char(fold(c)),
                _ => match from_w3c(part) {
                    Some(i) => TriggerKey::Physical(i),
                    None => match OLD_NAMES.iter().find(|(old, _)| *old == part) {
                        Some((_, name)) => TriggerKey::Physical(physical(name)?),
                        None => TriggerKey::Char(OLD_CHARS.iter().find(|(old, _)| *old == part)?.1),
                    },
                },
            });
        }
        Some(Trigger { mods, key: key? })
    }

    /// The trigger as a shortcut label, "Shift+Ctrl+C".
    pub fn label(&self) -> String {
        let key = match self.key {
            TriggerKey::Char(c) => char_label(c),
            TriggerKey::Physical(i) => PHYSICAL[i].1.label(),
        };
        mods_label(self.mods) + &key
    }
}

/// What ghostty's Action.parse makes of the actions tapust has; `None`
/// for `unbind`.
fn parse_action(input: &str) -> Option<Option<Binding>> {
    let (name, param) = match input.split_once(':') {
        Some((name, param)) => (name, Some(param)),
        None => (input, None),
    };
    let amount = |p: Option<&str>| p?.parse::<f32>().ok().filter(|a| a.is_finite());
    Some(Some(match (name, param) {
        ("unbind", None) => return Some(None),
        ("copy_to_clipboard", None | Some("mixed")) => Binding::Copy,
        ("paste_from_clipboard", None) => Binding::Paste { primary: false },
        ("paste_from_selection", None) => Binding::Paste { primary: true },
        ("select_all", None) => Binding::SelectAll,
        ("start_search", None) => Binding::StartSearch,
        ("scroll_page_up", None) => Binding::Scroll(Scroll::PageUp),
        ("scroll_page_down", None) => Binding::Scroll(Scroll::PageDown),
        ("scroll_to_top", None) => Binding::Scroll(Scroll::Top),
        ("scroll_to_bottom", None) => Binding::Scroll(Scroll::Bottom),
        ("jump_to_prompt", Some(p)) => Binding::Scroll(Scroll::Prompt(p.parse().ok()?)),
        ("increase_font_size", p) => Binding::FontSize(FontSize::Increase(amount(p)?)),
        ("decrease_font_size", p) => Binding::FontSize(FontSize::Decrease(amount(p)?)),
        ("reset_font_size", None) => Binding::FontSize(FontSize::Reset),
        ("toggle_command_palette", None) => Binding::ToggleCommandPalette,
        ("open_config", None | Some("os_open")) => Binding::OpenConfig { new_window: false },
        ("open_config", Some("new_window")) => Binding::OpenConfig { new_window: true },
        ("reload_config", None) => Binding::ReloadConfig,
        ("new_window", None) => Binding::NewWindow,
        ("previous_tab", None) => Binding::Tab { next: false },
        ("next_tab", None) => Binding::Tab { next: true },
        _ => return None,
    }))
}

/// The `keybind` option: triggers and their bindings, in the order they
/// were last set.
#[derive(Clone, Debug, PartialEq)]
pub struct Keybinds(Vec<(Trigger, Bound)>);

impl Default for Keybinds {
    /// ghostty's default keybinds on Linux for the actions tapust has, in
    /// ghostty's order: the last trigger set for an action is the one the
    /// command palette shows. tapust also binds the keypad's Insert as
    /// Insert.
    fn default() -> Keybinds {
        let mut keybinds = Keybinds(Vec::new());
        for entry in [
            "ctrl+shift+,=reload_config",
            "ctrl+,=open_config",
            "copy=copy_to_clipboard:mixed",
            "paste=paste_from_clipboard",
            "ctrl+numpad_insert=copy_to_clipboard:mixed",
            "ctrl+insert=copy_to_clipboard:mixed",
            "shift+insert=paste_from_clipboard",
            "performable:ctrl+shift+c=copy_to_clipboard:mixed",
            "performable:ctrl+shift+v=paste_from_clipboard",
            "ctrl+==increase_font_size:1",
            "ctrl++=increase_font_size:1",
            "ctrl+-=decrease_font_size:1",
            "ctrl+0=reset_font_size",
            "ctrl+shift+n=new_window",
            "shift+home=scroll_to_top",
            "shift+end=scroll_to_bottom",
            "shift+page_up=scroll_page_up",
            "shift+page_down=scroll_page_down",
            "ctrl+shift+arrow_up=jump_to_prompt:-1",
            "ctrl+shift+arrow_down=jump_to_prompt:1",
            "performable:ctrl+shift+f=start_search",
            "ctrl+shift+a=select_all",
            "shift+numpad_insert=paste_from_selection",
            "shift+insert=paste_from_selection",
            "ctrl+shift+p=toggle_command_palette",
        ] {
            keybinds.parse(entry).expect("a default keybind");
        }
        keybinds
    }
}

impl Keybinds {
    /// `keybind = clear`.
    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// One `keybind` value, `[performable:][unconsumed:]trigger=action`,
    /// which replaces the trigger's binding (Binding.Parser and
    /// Set.parseAndPut without sequences, chains, key tables and the all:
    /// and global: prefixes); `None` when tapust cannot take it.
    pub fn parse(&mut self, input: &str) -> Option<()> {
        let (mut performable, mut consumed) = (false, true);
        let mut rest = input;
        while let Some((prefix, after)) = rest.split_once(':') {
            match prefix {
                "performable" if !performable => performable = true,
                "unconsumed" if consumed => consumed = false,
                "performable" | "unconsumed" | "all" | "global" => return None,
                _ => break,
            }
            rest = after;
        }
        // The `=` that ends the trigger is not followed by `+` or `=`, which
        // make it the trigger's key (`ctrl+==...`, `=+ctrl=...`).
        let bytes = rest.as_bytes();
        let eq = (0..bytes.len())
            .find(|&i| bytes[i] == b'=' && !(i + 1 < bytes.len() && matches!(bytes[i + 1], b'+' | b'=')))?;
        let trigger = &rest[..eq];
        if trigger.contains('>') {
            return None;
        }
        let trigger = Trigger::parse(trigger)?;
        let binding = parse_action(&rest[eq + 1..])?;
        self.0.retain(|(t, _)| *t != trigger);
        if let Some(binding) = binding {
            self.0.push((trigger, Bound { binding, performable, consumed }));
        }
        Some(())
    }

    /// ghostty's Set.getEvent: the binding of the physical key, else of
    /// the character the key types, else of its unshifted character. A
    /// character that has no case and needs Shift to be typed also binds
    /// without the Shift (ctrl++ is ctrl+shift+= on a US layout); a letter's
    /// Shift counts (ctrl+a is not ctrl+shift+a).
    pub fn lookup(&self, press: &Press) -> Option<Bound> {
        let held = press.mods;
        let find = |matches: &dyn Fn(&Trigger) -> bool| self.0.iter().rev().find(|(t, _)| matches(t)).map(|(_, b)| *b);
        let physical = |t: &Trigger| {
            t.mods == held && matches!(t.key, TriggerKey::Physical(i) if PHYSICAL[i].1.matches(press))
        };
        let typed = press.char();
        let by_typed = |c: char| {
            let key = TriggerKey::Char(fold(c));
            let shifted = press.consumed.contains(M::SHIFT) && !c.is_lowercase() && !c.is_uppercase();
            let unshifted = held.difference(M::SHIFT);
            find(&|t: &Trigger| t.key == key && t.mods == held)
                .or_else(|| find(&|t: &Trigger| shifted && t.key == key && t.mods == unshifted))
        };
        let by_unshifted = |u: char| find(&|t: &Trigger| t.mods == held && t.key == TriggerKey::Char(fold(u)));
        find(&physical).or_else(|| typed.and_then(by_typed)).or_else(|| press.unshifted.and_then(by_unshifted))
    }

    /// The trigger last set for `binding`, which menus and the palette show.
    pub fn trigger(&self, binding: Binding) -> Option<Trigger> {
        self.0.iter().rev().find(|(_, b)| b.binding == binding).map(|(t, _)| *t)
    }
}

/// ghostty's increase_font_size, decrease_font_size and reset_font_size
/// from a pane's `points`; reset goes back to `base`.
pub fn font_points(points: f32, change: FontSize, base: f32) -> f32 {
    match change {
        FontSize::Increase(delta) => (points + delta.max(0.0)).min(MAX_POINTS),
        FontSize::Decrease(delta) => (points - delta.max(0.0)).max(MIN_POINTS),
        FontSize::Reset => base,
    }
}

/// The lines `scroll` moves the view up into the scrollback (negative:
/// down), for `Terminal::scroll_view`, which keeps it within the scrollback.
pub fn scroll_delta(term: &Terminal, scroll: Scroll) -> isize {
    let (rows, offset) = (term.rows() as isize, term.view_offset() as isize);
    match scroll {
        Scroll::PageUp => rows,
        Scroll::PageDown => -rows,
        Scroll::Top => term.history_len() as isize - offset,
        Scroll::Bottom => -offset,
        Scroll::Prompt(delta) => {
            // ghostty's PageList.scrollPrompt: the delta-th prompt, or the
            // last one there is.
            let mut top = term.view_top();
            for _ in 0..delta.unsigned_abs() {
                match prompt_line(term, top, delta < 0) {
                    Some(line) => top = line,
                    None => break,
                }
            }
            term.view_top() as isize - top as isize
        }
    }
}

/// The first line of the nearest prompt that starts above line `top`, or
/// below it past the continuation lines of a prompt there. The view cannot
/// go below the screen, so a prompt on the screen brings it to the bottom.
fn prompt_line(term: &Terminal, top: u64, up: bool) -> Option<u64> {
    if up {
        return selection::prompt_above(term, top.checked_sub(1)?);
    }
    let mut start = top + 1;
    if term.line_prompt(top) != PromptMark::None {
        while term.line_prompt(start) == PromptMark::Continuation && start + 1 < term.end_line() {
            start += 1;
        }
    }
    selection::prompt_below(term, start).map(|(line, _)| line)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const CTRL: M = M::CONTROL;
    const SHIFT: M = M::SHIFT;

    fn ctrl_shift() -> M {
        CTRL | SHIFT
    }

    pub fn ch(s: &str) -> Key {
        Key::Character(s.into())
    }

    pub fn named(n: NamedKey) -> Key {
        Key::Named(n)
    }

    /// A press without its physical key or unshifted character.
    pub fn press(key: Key, mods: M) -> Press {
        Press { key, code: None, location: KeyLocation::Standard, mods, consumed: M::empty(), unshifted: None }
    }

    /// A press on the keypad.
    fn pad(key: Key, mods: M) -> Press {
        Press { location: KeyLocation::Numpad, ..press(key, mods) }
    }

    fn binding(press: Press) -> Option<Binding> {
        Keybinds::default().lookup(&press).map(|b| b.binding)
    }

    fn bound(keybinds: &Keybinds, key: Key, mods: M) -> Option<Bound> {
        keybinds.lookup(&press(key, mods))
    }

    fn performable(key: Key, mods: M) -> bool {
        bound(&Keybinds::default(), key, mods).unwrap().performable
    }

    const PREVIOUS_PROMPT: Binding = Binding::Scroll(Scroll::Prompt(-1));
    const NEXT_PROMPT: Binding = Binding::Scroll(Scroll::Prompt(1));

    #[test]
    fn clipboard_keys() {
        let paste = Some(Binding::Paste { primary: false });
        let insert = || named(NamedKey::Insert);
        assert_eq!(binding(press(ch("C"), ctrl_shift())), Some(Binding::Copy));
        assert!(performable(ch("C"), ctrl_shift()));
        assert_eq!(binding(press(ch("c"), ctrl_shift())), Some(Binding::Copy));
        assert_eq!(binding(press(insert(), CTRL)), Some(Binding::Copy));
        assert!(!performable(insert(), CTRL));
        assert_eq!(binding(pad(insert(), CTRL)), Some(Binding::Copy));
        assert_eq!(binding(press(named(NamedKey::Copy), M::empty())), Some(Binding::Copy));
        assert_eq!(binding(press(ch("V"), ctrl_shift())), paste);
        assert_eq!(binding(press(named(NamedKey::Paste), M::empty())), paste);
        assert_eq!(binding(press(insert(), SHIFT)), Some(Binding::Paste { primary: true }));
        assert_eq!(binding(pad(insert(), SHIFT)), Some(Binding::Paste { primary: true }));
        // ctrl+c, the tmux prefix and other modifiers stay with the program.
        assert_eq!(binding(press(ch("c"), CTRL)), None);
        assert_eq!(binding(press(ch("b"), CTRL)), None);
        assert_eq!(binding(press(ch("C"), ctrl_shift() | M::ALT)), None);
        assert_eq!(binding(press(ch("C"), ctrl_shift() | M::SUPER)), None);
        assert_eq!(binding(press(insert(), M::empty())), None);
        assert_eq!(binding(press(named(NamedKey::Copy), CTRL)), None);
    }

    #[test]
    fn view_and_selection_keys() {
        let key = |n| press(named(n), SHIFT);
        assert_eq!(binding(key(NamedKey::PageUp)), Some(Binding::Scroll(Scroll::PageUp)));
        assert_eq!(binding(key(NamedKey::PageDown)), Some(Binding::Scroll(Scroll::PageDown)));
        assert_eq!(binding(key(NamedKey::Home)), Some(Binding::Scroll(Scroll::Top)));
        assert_eq!(binding(key(NamedKey::End)), Some(Binding::Scroll(Scroll::Bottom)));
        assert_eq!(binding(press(named(NamedKey::ArrowUp), ctrl_shift())), Some(PREVIOUS_PROMPT));
        assert_eq!(binding(press(named(NamedKey::ArrowDown), ctrl_shift())), Some(NEXT_PROMPT));
        assert_eq!(binding(press(ch("A"), ctrl_shift())), Some(Binding::SelectAll));
        assert_eq!(binding(press(ch("F"), ctrl_shift())), Some(Binding::StartSearch));
        assert_eq!(binding(press(ch("N"), ctrl_shift())), Some(Binding::NewWindow));
        assert_eq!(binding(press(ch("P"), ctrl_shift())), Some(Binding::ToggleCommandPalette));
        assert_eq!(binding(press(ch("p"), CTRL)), None);
        assert_eq!(binding(press(named(NamedKey::PageUp), M::empty())), None);
        assert_eq!(binding(press(named(NamedKey::PageUp), CTRL)), None);
        assert_eq!(binding(pad(named(NamedKey::PageUp), SHIFT)), None);
        assert_eq!(binding(press(named(NamedKey::ArrowUp), SHIFT)), None);
        assert_eq!(binding(press(ch("a"), CTRL)), None);
    }

    /// A press whose character the layout made with Shift.
    fn shifted(key: Key, mods: M) -> Option<Binding> {
        binding(Press { consumed: SHIFT, ..press(key, mods) })
    }

    #[test]
    fn font_size_keys_go_by_the_character_typed() {
        let increase = Some(Binding::FontSize(FontSize::Increase(1.0)));
        assert_eq!(binding(press(ch("="), CTRL)), increase);
        assert_eq!(binding(press(ch("+"), CTRL)), increase);
        assert_eq!(shifted(ch("+"), ctrl_shift()), increase);
        assert_eq!(binding(press(ch("+"), ctrl_shift())), None);
        assert_eq!(binding(pad(ch("+"), CTRL)), increase);
        assert_eq!(binding(press(ch("-"), CTRL)), Some(Binding::FontSize(FontSize::Decrease(1.0))));
        assert_eq!(binding(pad(ch("-"), CTRL)), Some(Binding::FontSize(FontSize::Decrease(1.0))));
        assert_eq!(binding(press(ch("0"), CTRL)), Some(Binding::FontSize(FontSize::Reset)));
        assert_eq!(binding(press(ch("="), M::empty())), None);
        assert_eq!(binding(press(ch("="), CTRL | M::ALT)), None);
        // ctrl+shift+- types `_` (C-_ for the program), ctrl+shift+0 `)`.
        assert_eq!(shifted(ch("_"), ctrl_shift()), None);
        assert_eq!(shifted(ch(")"), ctrl_shift()), None);
        // Shift typing a letter is no Shift to leave out.
        assert_eq!(shifted(ch("C"), ctrl_shift()), Some(Binding::Copy));
        assert_eq!(shifted(ch("P"), ctrl_shift()), Some(Binding::ToggleCommandPalette));
    }

    /// ctrl+, opens the configuration and ctrl+shift+, reloads it: on a US
    /// layout Shift makes the comma key type `<`, so the reload binds by
    /// the key's unshifted character.
    #[test]
    fn configuration_keys() {
        let keybinds = Keybinds::default();
        let press = |c: &str, mods, unshifted| {
            let press = Press { code: Some(KeyCode::Comma), unshifted, ..press(ch(c), mods) };
            keybinds.lookup(&press).map(|b| b.binding)
        };
        assert_eq!(press(",", CTRL, Some(',')), Some(Binding::OpenConfig { new_window: false }));
        assert_eq!(press("<", ctrl_shift(), Some(',')), Some(Binding::ReloadConfig));
        // A layout whose comma key types a comma with Shift too.
        assert_eq!(press(",", ctrl_shift(), Some(',')), Some(Binding::ReloadConfig));
        assert_eq!(press("<", CTRL, Some('<')), None);
        assert_eq!(press(",", M::empty(), Some(',')), None);
    }

    fn keybinds(entries: &[&str]) -> Keybinds {
        let mut keybinds = Keybinds::default();
        for entry in entries {
            keybinds.parse(entry).unwrap_or_else(|| panic!("{entry}"));
        }
        keybinds
    }

    #[test]
    fn triggers_read_as_ghostty_reads_them() {
        let char_key = |mods, c| Some(Trigger { mods, key: TriggerKey::Char(c) });
        let physical_key = |mods, name| Some(Trigger { mods, key: TriggerKey::Physical(physical(name).unwrap()) });
        assert_eq!(Trigger::parse("ctrl+shift+a"), char_key(ctrl_shift(), 'a'));
        assert_eq!(Trigger::parse("shift+A+control"), char_key(ctrl_shift(), 'a'));
        assert_eq!(Trigger::parse("alt+opt"), None);
        assert_eq!(Trigger::parse("super+cmd+a"), None);
        assert_eq!(Trigger::parse("ctrl++"), char_key(CTRL, '+'));
        assert_eq!(Trigger::parse("+"), char_key(M::empty(), '+'));
        assert_eq!(Trigger::parse("ctrl+plus"), char_key(CTRL, '+'));
        assert_eq!(Trigger::parse("ctrl+\u{e9}"), char_key(CTRL, '\u{e9}'));
        assert_eq!(Trigger::parse("ctrl+\u{c9}"), char_key(CTRL, '\u{e9}'));
        assert_eq!(Trigger::parse("option+command+f5"), physical_key(M::ALT | M::SUPER, "f5"));
        assert_eq!(Trigger::parse("KeyA"), physical_key(M::empty(), "key_a"));
        assert_eq!(Trigger::parse("shift+ArrowUp"), physical_key(SHIFT, "arrow_up"));
        assert_eq!(Trigger::parse("up"), physical_key(M::empty(), "arrow_up"));
        assert_eq!(Trigger::parse("kp_insert"), physical_key(M::empty(), "numpad_insert"));
        assert_eq!(Trigger::parse("Digit1"), physical_key(M::empty(), "digit_1"));
        for bad in ["", "ctrl", "ctrl+", "a+b", "ctrl+ab", "catch_all", "hyper+a", "audio_volume_up"] {
            assert_eq!(Trigger::parse(bad), None, "{bad:?}");
        }
    }

    /// ghostty binds ctrl+page_up and ctrl+page_down to the tabs; tapust
    /// leaves them to the terminal unless the configuration binds them.
    #[test]
    fn tabs_are_switched_by_configured_keys_only() {
        let (up, down) = (named(NamedKey::PageUp), named(NamedKey::PageDown));
        assert_eq!(bound(&Keybinds::default(), up.clone(), CTRL), None);
        assert_eq!(bound(&Keybinds::default(), down.clone(), CTRL), None);
        let k = keybinds(&["ctrl+page_up=previous_tab", "performable:ctrl+page_down=next_tab"]);
        let previous = Bound { binding: Binding::Tab { next: false }, performable: false, consumed: true };
        assert_eq!(bound(&k, up, CTRL), Some(previous));
        let next = Bound { binding: Binding::Tab { next: true }, performable: true, consumed: true };
        assert_eq!(bound(&k, down, CTRL), Some(next));
        assert_eq!(parse_action("next_tab:1"), None);
    }

    #[test]
    fn keybinds_set_unbind_and_clear() {
        let k = keybinds(&[
            "ctrl+shift+k=scroll_page_up",
            "ctrl+shift+c=unbind",
            "unconsumed:ctrl+shift+j=jump_to_prompt:-3",
            "performable:ctrl+shift+v=copy_to_clipboard",
            "ctrl+==increase_font_size:2.5",
            "alt+f1=open_config:new_window",
        ]);
        let get = |key, mods| bound(&k, key, mods);
        assert_eq!(get(ch("K"), ctrl_shift()).map(|b| b.binding), Some(Binding::Scroll(Scroll::PageUp)));
        assert_eq!(get(ch("C"), ctrl_shift()), None);
        let jump = get(ch("J"), ctrl_shift()).unwrap();
        let flags = (jump.binding, jump.consumed, jump.performable);
        assert_eq!(flags, (Binding::Scroll(Scroll::Prompt(-3)), false, false));
        assert_eq!(get(ch("V"), ctrl_shift()), Some(Bound { binding: Binding::Copy, performable: true, consumed: true }));
        assert_eq!(get(ch("="), CTRL).map(|b| b.binding), Some(Binding::FontSize(FontSize::Increase(2.5))));
        assert_eq!(get(named(NamedKey::F1), M::ALT).map(|b| b.binding), Some(Binding::OpenConfig { new_window: true }));
        // The other defaults stay.
        assert_eq!(get(named(NamedKey::Insert), CTRL).map(|b| b.binding), Some(Binding::Copy));
        let mut cleared = k.clone();
        cleared.clear();
        assert_eq!(bound(&cleared, named(NamedKey::Insert), CTRL), None);
        cleared.parse("ctrl+insert=select_all").unwrap();
        assert_eq!(bound(&cleared, named(NamedKey::Insert), CTRL).map(|b| b.binding), Some(Binding::SelectAll));
    }

    #[test]
    fn keybinds_tapust_cannot_take() {
        for bad in [
            "ctrl+a",
            "ctrl+a=",
            "ctrl+a=new_tab",
            "ctrl+a=ignore",
            "ctrl+a=copy_to_clipboard:vt",
            "ctrl+a=scroll_page_up:1",
            "ctrl+a=increase_font_size",
            "ctrl+a=increase_font_size:big",
            "ctrl+a=jump_to_prompt:40000",
            "ctrl+a=open_config:elsewhere",
            "ctrl+a>n=select_all",
            "chain=select_all",
            "foo/ctrl+a=select_all",
            "global:ctrl+a=select_all",
            "all:ctrl+a=select_all",
            "performable:performable:ctrl+a=select_all",
            "=select_all",
        ] {
            assert_eq!(Keybinds::default().parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn writing_system_keys_bind_by_their_physical_key() {
        let k = keybinds(&["ctrl+key_q=select_all"]);
        // The physical Q key is the `a` of an AZERTY layout.
        let press = |code| k.lookup(&Press { code: Some(code), unshifted: Some('a'), ..press(ch("a"), CTRL) });
        assert_eq!(press(KeyCode::KeyQ).map(|b| b.binding), Some(Binding::SelectAll));
        assert_eq!(press(KeyCode::KeyA), None);
    }

    #[test]
    fn keypad_keys_bind_apart_from_the_others() {
        let k = keybinds(&["ctrl+numpad_8=select_all", "ctrl+numpad_up=reload_config", "ctrl+numpad_begin=start_search"]);
        let get = |press: Press| k.lookup(&press).map(|b| b.binding);
        assert_eq!(get(pad(ch("8"), CTRL)), Some(Binding::SelectAll));
        assert_eq!(get(press(ch("8"), CTRL)), None);
        assert_eq!(get(pad(named(NamedKey::ArrowUp), CTRL)), Some(Binding::ReloadConfig));
        assert_eq!(get(press(named(NamedKey::ArrowUp), CTRL)), None);
        let unnamed = Key::Unidentified(winit::keyboard::NativeKey::Unidentified);
        let begin = Press { code: Some(KeyCode::Numpad5), ..pad(unnamed, CTRL) };
        assert_eq!(get(begin), Some(Binding::StartSearch));
    }

    #[test]
    fn the_last_trigger_set_for_an_action_is_its_label() {
        let k = Keybinds::default();
        let label = |binding| k.trigger(binding).map(|t| t.label());
        assert_eq!(label(Binding::Copy).as_deref(), Some("Shift+Ctrl+C"));
        assert_eq!(label(Binding::Paste { primary: true }).as_deref(), Some("Shift+Insert"));
        assert_eq!(label(Binding::FontSize(FontSize::Increase(1.0))).as_deref(), Some("Ctrl++"));
        assert_eq!(label(Binding::Scroll(Scroll::Prompt(-1))).as_deref(), Some("Shift+Ctrl+Up"));
        assert_eq!(label(Binding::ReloadConfig).as_deref(), Some("Shift+Ctrl+,"));
        let k = keybinds(&["ctrl+key_a=reload_config", "ctrl+shift+,=unbind"]);
        assert_eq!(k.trigger(Binding::ReloadConfig).map(|t| t.label()).as_deref(), Some("Ctrl+A"));
        assert_eq!(k.trigger(Binding::FontSize(FontSize::Increase(2.0))), None);
    }

    #[test]
    fn font_sizes_step_within_bounds() {
        assert_eq!(font_points(12.0, FontSize::Increase(1.0), 12.0), 13.0);
        assert_eq!(font_points(12.0, FontSize::Decrease(1.5), 12.0), 10.5);
        assert_eq!(font_points(12.0, FontSize::Increase(-3.0), 12.0), 12.0);
        assert_eq!(font_points(MIN_POINTS, FontSize::Decrease(1.0), 12.0), MIN_POINTS);
        assert_eq!(font_points(MAX_POINTS, FontSize::Increase(1.0), 12.0), MAX_POINTS);
        assert_eq!(font_points(30.0, FontSize::Reset, 16.0), 16.0);
    }

    fn scrolled(t: &mut Terminal, scroll: Scroll) -> u64 {
        let delta = scroll_delta(t, scroll);
        t.scroll_view(delta);
        t.view_top()
    }

    #[test]
    fn pages_and_ends_of_the_scrollback() {
        let mut t = Terminal::new(10, 4, 100);
        for i in 0..30 {
            t.feed(format!("{i}\r\n").as_bytes());
        }
        // 31 lines: 27 in the scrollback, the screen shows lines 27 to 30.
        assert_eq!(t.view_top(), 27);
        assert_eq!(scrolled(&mut t, Scroll::PageUp), 23);
        assert_eq!(scrolled(&mut t, Scroll::PageUp), 19);
        assert_eq!(scrolled(&mut t, Scroll::PageDown), 23);
        assert_eq!(scrolled(&mut t, Scroll::Top), 0);
        assert_eq!(scrolled(&mut t, Scroll::PageUp), 0);
        assert_eq!(scrolled(&mut t, Scroll::Bottom), 27);
        assert_eq!(scrolled(&mut t, Scroll::PageDown), 27);
        // The alternate screen has no scrollback to move in.
        t.feed(b"\x1b[?1049h");
        for scroll in [Scroll::PageUp, Scroll::Top] {
            scrolled(&mut t, scroll);
            assert_eq!(t.view_offset(), 0);
        }
    }

    #[test]
    fn jumps_put_the_previous_or_next_prompt_at_the_top() {
        let mut t = Terminal::new(20, 4, 100);
        for i in 0..3 {
            t.feed(format!("\x1b]133;A\x07$ \x1b]133;B\x07cmd{i}\r\n\x1b]133;C\x07").as_bytes());
            for j in 0..5 {
                t.feed(format!("out{i}.{j}\r\n").as_bytes());
            }
        }
        t.feed(b"\x1b]133;A\x07$ ");
        // Prompts start lines 0, 6, 12 and 18; the screen shows 15 to 18.
        assert_eq!(t.view_top(), 15);
        assert_eq!(scrolled(&mut t, Scroll::Prompt(-1)), 12);
        assert_eq!(scrolled(&mut t, Scroll::Prompt(-1)), 6);
        assert_eq!(scrolled(&mut t, Scroll::Prompt(-1)), 0);
        assert_eq!(scroll_delta(&t, Scroll::Prompt(-1)), 0);
        assert_eq!(scrolled(&mut t, Scroll::Prompt(1)), 6);
        assert_eq!(scrolled(&mut t, Scroll::Prompt(1)), 12);
        // The last prompt is on the screen: the view goes to the bottom.
        assert_eq!(scrolled(&mut t, Scroll::Prompt(1)), 15);
        assert_eq!(scrolled(&mut t, Scroll::Prompt(1)), 15);
        // Between prompts, up goes to the one above the top line.
        t.scroll_view(7);
        assert_eq!(t.view_top(), 8);
        assert_eq!(scrolled(&mut t, Scroll::Prompt(-1)), 6);
        // More prompts at once, as far as there are.
        assert_eq!(scroll_delta(&t, Scroll::Prompt(0)), 0);
        assert_eq!(scrolled(&mut t, Scroll::Prompt(2)), 15);
        assert_eq!(scrolled(&mut t, Scroll::Prompt(-2)), 6);
        assert_eq!(scrolled(&mut t, Scroll::Prompt(-5)), 0);
        assert_eq!(scrolled(&mut t, Scroll::Prompt(2)), 12);
    }

    #[test]
    fn jumps_skip_the_continuation_lines_of_a_prompt() {
        let mut t = Terminal::new(20, 3, 100);
        for i in 0..2 {
            // A two-line prompt: the line feed inside it marks a continuation.
            t.feed(format!("\x1b]133;A\x07${i}\r\n> \x1b]133;B\x07cmd\r\n\x1b]133;C\x07out\r\nout\r\n").as_bytes());
        }
        t.feed(b"\x1b]133;A\x07$ ");
        assert_eq!(t.line_prompt(1), PromptMark::Continuation);
        assert_eq!(t.line_prompt(5), PromptMark::Continuation);
        // Prompts start lines 0, 4 and 8; the screen shows 6 to 8.
        assert_eq!(t.view_top(), 6);
        assert_eq!(scrolled(&mut t, Scroll::Prompt(-1)), 4);
        assert_eq!(scrolled(&mut t, Scroll::Prompt(-1)), 0);
        assert_eq!(scrolled(&mut t, Scroll::Prompt(1)), 4);
        assert_eq!(scrolled(&mut t, Scroll::Prompt(1)), 6);
    }

    #[test]
    fn no_prompt_no_jump() {
        let mut t = Terminal::new(10, 4, 100);
        for i in 0..30 {
            t.feed(format!("{i}\r\n").as_bytes());
        }
        assert_eq!(scroll_delta(&t, Scroll::Prompt(-1)), 0);
        t.scroll_view(10);
        assert_eq!(scroll_delta(&t, Scroll::Prompt(-1)), 0);
        assert_eq!(scroll_delta(&t, Scroll::Prompt(1)), 0);
    }
}
