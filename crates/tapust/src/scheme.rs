//! The colors, which only a theme file sets: every color tapust draws, in
//! TOML, YAML, JSON or JSONC, the format told by the file's extension. What
//! a theme leaves out is tapust's own color.

use std::collections::HashMap;
use std::fmt;
use std::sync::OnceLock;

use serde::de::{self, DeserializeOwned, Deserializer, MapAccess, Visitor};
use serde::Deserialize;
use term::Rgb;

use crate::theme;

/// The extensions of theme files, in the order a theme's name is looked
/// for with them.
pub const EXTENSIONS: [&str; 5] = ["toml", "yaml", "yml", "json", "jsonc"];

/// ghostty's TerminalColor: a color, or the colors of the cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalColor {
    Rgb(Rgb),
    CellForeground,
    CellBackground,
}

/// A theme's colors.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct Scheme {
    #[serde(deserialize_with = "rgb")]
    pub background: Rgb,
    #[serde(deserialize_with = "rgb")]
    pub foreground: Rgb,
    /// Indexes from 0 to 255 to their colors, over tapust's.
    #[serde(deserialize_with = "palette")]
    pub palette: [Rgb; 256],
    pub cursor: Option<TerminalColor>,
    pub cursor_text: Option<TerminalColor>,
    pub selection_foreground: Option<TerminalColor>,
    pub selection_background: Option<TerminalColor>,
    /// Unset, a shade between the background and the foreground.
    #[serde(deserialize_with = "some_rgb")]
    pub split_divider: Option<Rgb>,
    /// Unset, the background.
    #[serde(deserialize_with = "some_rgb")]
    pub unfocused_split_fill: Option<Rgb>,
    pub search: Search,
    pub tab_bar: TabBar,
    pub ui: Ui,
}

impl Default for Scheme {
    fn default() -> Scheme {
        Scheme {
            background: theme::BACKGROUND,
            foreground: theme::FOREGROUND,
            palette: theme::palette(),
            cursor: None,
            cursor_text: None,
            selection_foreground: None,
            selection_background: None,
            split_divider: None,
            unfocused_split_fill: None,
            search: Search::default(),
            tab_bar: TabBar::default(),
            ui: Ui::default(),
        }
    }
}

/// The matches of a search, and the one it is at.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct Search {
    pub foreground: TerminalColor,
    pub background: TerminalColor,
    pub selected_foreground: TerminalColor,
    pub selected_background: TerminalColor,
}

/// ghostty's: black on golden yellow, the selected match on orange.
impl Default for Search {
    fn default() -> Search {
        let rgb = |v: u32| TerminalColor::Rgb(Rgb { r: (v >> 16) as u8, g: (v >> 8) as u8, b: v as u8 });
        Search {
            foreground: rgb(0x000000),
            background: rgb(0xFFE082),
            selected_foreground: rgb(0x000000),
            selected_background: rgb(0xF2A57E),
        }
    }
}

/// The tab bar's colors; unset ones are the interface's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct TabBar {
    /// The bar, and the tabs not selected.
    #[serde(deserialize_with = "some_rgb")]
    pub background: Option<Rgb>,
    #[serde(deserialize_with = "some_rgb")]
    pub active_background: Option<Rgb>,
    #[serde(deserialize_with = "some_rgb")]
    pub active_foreground: Option<Rgb>,
    #[serde(deserialize_with = "some_rgb")]
    pub inactive_foreground: Option<Rgb>,
    /// The line under the selected tab.
    #[serde(deserialize_with = "some_rgb")]
    pub indicator: Option<Rgb>,
    /// The title of a tab that rang its bell.
    #[serde(deserialize_with = "some_rgb")]
    pub attention: Option<Rgb>,
    /// The line between two tabs.
    #[serde(deserialize_with = "some_rgb")]
    pub separator: Option<Rgb>,
}

/// The interface's colors (dialogs, menus, lists, the search box, toasts,
/// labels, the scrollbar, the progress bar, the exit banner); unset ones
/// are mixed from the background, the foreground and the palette.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct Ui {
    #[serde(deserialize_with = "some_rgb")]
    pub foreground: Option<Rgb>,
    /// Secondary text, close buttons, the drag handle.
    #[serde(deserialize_with = "some_rgb")]
    pub dim_foreground: Option<Rgb>,
    /// Entries, a dialog's text, buttons.
    #[serde(deserialize_with = "some_rgb")]
    pub background: Option<Rgb>,
    /// A box's background.
    #[serde(deserialize_with = "some_rgb")]
    pub panel: Option<Rgb>,
    /// A selected row or a focused button.
    #[serde(deserialize_with = "some_rgb")]
    pub selection: Option<Rgb>,
    #[serde(deserialize_with = "some_rgb")]
    pub border: Option<Rgb>,
    #[serde(deserialize_with = "some_rgb")]
    pub accent: Option<Rgb>,
    #[serde(deserialize_with = "some_rgb")]
    pub error: Option<Rgb>,
    #[serde(deserialize_with = "some_rgb")]
    pub success: Option<Rgb>,
}

/// Why a theme file cannot be read, and where: its line and column.
#[derive(Debug, PartialEq, Eq)]
pub struct Failure {
    pub at: Option<(usize, usize)>,
    pub message: String,
}

/// A theme file's colors, read in the format of its `extension`.
pub fn parse(extension: &str, text: &[u8]) -> Result<Scheme, Failure> {
    read(extension, text)
}

/// A file of `extension`'s format (TOML, YAML, JSON or JSONC) read as a
/// `T`: the theme files and the configuration files. A failure says
/// where it is when the format's reader does.
pub fn read<T: DeserializeOwned>(extension: &str, text: &[u8]) -> Result<T, Failure> {
    let failure = |at, message: String| Failure { at, message };
    let text = std::str::from_utf8(text).map_err(|e| failure(Some(line_column(text, e.valid_up_to())), "it is not UTF-8".to_owned()))?;
    match extension {
        "toml" => toml::from_str(text)
            .map_err(|e| failure(e.span().map(|s| line_column(text.as_bytes(), s.start)), e.message().to_owned())),
        "yaml" | "yml" => serde_saphyr::from_str(text).map_err(|e| {
            let at = e.location().filter(|l| l.line() > 0).map(|l| (l.line() as usize, l.column() as usize));
            failure(at, yaml_message(&e))
        }),
        "json" => json(text),
        "jsonc" => json(&jsonc_to_json(text)),
        _ => Err(failure(None, format!("the file must end in .{}", EXTENSIONS.join(", .")))),
    }
}

fn json<T: DeserializeOwned>(text: &str) -> Result<T, Failure> {
    serde_json::from_str(text).map_err(|e| {
        let mut message = e.to_string();
        // serde_json's message ends with where it is.
        if let Some(at) = message.rfind(" at line ") {
            message.truncate(at);
        }
        Failure { at: (e.line() > 0).then(|| (e.line(), e.column())), message }
    })
}

/// serde-saphyr's message without the location and the snippet its
/// display adds.
fn yaml_message(e: &serde_saphyr::Error) -> String {
    let mut options = serde_saphyr::RenderOptions::default();
    options.snippets = serde_saphyr::SnippetMode::Off;
    let message = e.render_with_options(options);
    let message = message.lines().next().unwrap_or_default();
    // "... at line 3, column 7"
    match message.rfind(" at line ") {
        Some(at) => message[..at].to_owned(),
        None => message.to_owned(),
    }
}

/// The line and the column, from 1, of byte `at` of `text`.
fn line_column(text: &[u8], at: usize) -> (usize, usize) {
    let before = &text[..at.min(text.len())];
    let line_start = before.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let column = String::from_utf8_lossy(&before[line_start..]).chars().count() + 1;
    (before.iter().filter(|&&b| b == b'\n').count() + 1, column)
}

/// JSONC as JSON: its comments and trailing commas become spaces, which
/// leave the rest where it was for the lines and columns of the errors.
pub(crate) fn jsonc_to_json(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = b.to_vec();
    let blank = |out: &mut Vec<u8>, from: usize, to: usize| {
        for byte in &mut out[from..to] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    };
    // A comma that only blanks and comments have followed.
    let mut comma = None;
    let mut i = 0;
    while i < b.len() {
        match (b[i], b.get(i + 1)) {
            (b'"', _) => {
                comma = None;
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                i += 1;
            }
            (b'/', Some(b'/')) => {
                let end = b[i..].iter().position(|&c| c == b'\n').map_or(b.len(), |n| i + n);
                blank(&mut out, i, end);
                i = end;
            }
            (b'/', Some(b'*')) => {
                let end = text[i + 2..].find("*/").map_or(b.len(), |n| i + 2 + n + 2);
                blank(&mut out, i, end);
                i = end;
            }
            (b',', _) => {
                comma = Some(i);
                i += 1;
            }
            (b'}' | b']', _) => {
                if let Some(at) = comma.take() {
                    out[at] = b' ';
                }
                i += 1;
            }
            (c, _) => {
                if !c.is_ascii_whitespace() {
                    comma = None;
                }
                i += 1;
            }
        }
    }
    // Only whole comments and ASCII commas became spaces.
    String::from_utf8(out).expect("UTF-8 with ASCII spaces in it")
}

fn invalid(text: &str) -> String {
    format!("invalid color \"{text}\"")
}

fn rgb<'de, D: Deserializer<'de>>(d: D) -> Result<Rgb, D::Error> {
    let text = String::deserialize(d)?;
    parse_rgb(&text).ok_or_else(|| de::Error::custom(invalid(&text)))
}

/// A color, or none for a null.
fn some_rgb<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Rgb>, D::Error> {
    match Option::<String>::deserialize(d)? {
        Some(text) => parse_rgb(&text).map(Some).ok_or_else(|| de::Error::custom(invalid(&text))),
        None => Ok(None),
    }
}

impl<'de> Deserialize<'de> for TerminalColor {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        Ok(match text.as_str() {
            "cell-foreground" => TerminalColor::CellForeground,
            "cell-background" => TerminalColor::CellBackground,
            _ => TerminalColor::Rgb(parse_rgb(&text).ok_or_else(|| de::Error::custom(invalid(&text)))?),
        })
    }
}

/// The palette's entries over tapust's palette: a table of indexes, which
/// TOML and JSON write as strings and YAML as numbers, to colors.
fn palette<'de, D: Deserializer<'de>>(d: D) -> Result<[Rgb; 256], D::Error> {
    struct Index(usize);
    impl<'de> Deserialize<'de> for Index {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl Visitor<'_> for V {
                type Value = Index;
                fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                    f.write_str("a palette index from 0 to 255")
                }
                fn visit_u64<E: de::Error>(self, v: u64) -> Result<Index, E> {
                    if v < 256 { Ok(Index(v as usize)) } else { Err(E::invalid_value(de::Unexpected::Unsigned(v), &self)) }
                }
                fn visit_i64<E: de::Error>(self, v: i64) -> Result<Index, E> {
                    u64::try_from(v).map_err(|_| E::invalid_value(de::Unexpected::Signed(v), &self))?;
                    self.visit_u64(v as u64)
                }
                fn visit_str<E: de::Error>(self, v: &str) -> Result<Index, E> {
                    let n = v.parse().map_err(|_| E::invalid_value(de::Unexpected::Str(v), &self))?;
                    self.visit_u64(n)
                }
            }
            d.deserialize_any(V)
        }
    }
    struct Color(Rgb);
    impl<'de> Deserialize<'de> for Color {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            rgb(d).map(Color)
        }
    }
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = [Rgb; 256];
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a table of palette indexes to colors")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut palette = theme::palette();
            while let Some((Index(i), Color(rgb))) = map.next_entry()? {
                palette[i] = rgb;
            }
            Ok(palette)
        }
    }
    d.deserialize_map(V)
}

/// ghostty's RGB.parse: `#rgb`, `#rrggbb`, `#rrrgggbbb`, `#rrrrggggbbbb`,
/// an X11 color name, `rgb` or `rrggbb`, `rgb:r/g/b` (1 to 4 hex digits
/// each) or `rgbi:r/g/b` (intensities from 0 to 1).
pub fn parse_rgb(value: &str) -> Option<Rgb> {
    let input = value.trim_matches([' ', '\t']);
    if input.is_empty() {
        return None;
    }
    if let Some(hex) = input.strip_prefix('#') {
        return matches!(hex.len(), 3 | 6 | 9 | 12).then(|| hex_triplet(hex)).flatten();
    }
    if let Some(rgb) = x11_color(input) {
        return Some(rgb);
    }
    if matches!(input.len(), 3 | 6) {
        return hex_triplet(input);
    }
    let (intensity, parts) = match (input.strip_prefix("rgbi:"), input.strip_prefix("rgb:")) {
        (Some(parts), _) => (true, parts),
        (_, Some(parts)) => (false, parts),
        _ => return None,
    };
    let mut parts = parts.splitn(3, '/');
    let mut component = || {
        let part = parts.next()?;
        if intensity { from_intensity(part) } else { from_hex(part) }
    };
    Some(Rgb { r: component()?, g: component()?, b: component()? })
}

/// Three equally long groups of hex digits.
fn hex_triplet(hex: &str) -> Option<Rgb> {
    if !hex.is_ascii() {
        return None;
    }
    let n = hex.len() / 3;
    Some(Rgb { r: from_hex(&hex[..n])?, g: from_hex(&hex[n..2 * n])?, b: from_hex(&hex[2 * n..])? })
}

/// ghostty's RGB.fromHex: 1 to 4 hex digits scaled to 8 bits.
fn from_hex(digits: &str) -> Option<u8> {
    if digits.is_empty() || digits.len() > 4 || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(digits, 16).ok()?;
    let max = (1u32 << (4 * digits.len())) - 1;
    Some((value * 255 / max) as u8)
}

fn from_intensity(value: &str) -> Option<u8> {
    let v: f64 = value.parse().ok()?;
    (0.0..=1.0).contains(&v).then_some((v * 255.0) as u8)
}

/// X11's rgb.txt (MIT/X11 license, as ghostty ships it), by name in any case.
fn x11_color(name: &str) -> Option<Rgb> {
    static COLORS: OnceLock<HashMap<String, Rgb>> = OnceLock::new();
    let colors = COLORS.get_or_init(|| {
        let mut colors = HashMap::new();
        for line in include_str!("rgb.txt").lines().filter(|l| l.len() > 12) {
            let level = |at: usize| line[at..at + 3].trim().parse().expect("an rgb.txt level");
            let rgb = Rgb { r: level(0), g: level(4), b: level(8) };
            colors.entry(line[12..].trim().to_ascii_lowercase()).or_insert(rgb);
        }
        colors
    });
    colors.get(&name.to_ascii_lowercase()).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgb(v: u32) -> Rgb {
        Rgb { r: (v >> 16) as u8, g: (v >> 8) as u8, b: v as u8 }
    }

    fn fails(extension: &str, text: &str) -> (Option<(usize, usize)>, String) {
        let failure = parse(extension, text.as_bytes()).unwrap_err();
        (failure.at, failure.message)
    }

    // One theme, written in each format, has the same colors.
    #[test]
    fn the_four_formats_read_the_same_theme() {
        let toml = r##"
background = "#102030"
foreground = "white"
cursor = "cell-foreground"
split-divider = "#abc"

[palette]
1 = "#ff0000"
255 = "#010203"

[search]
selected-background = "cell-background"

[tab-bar]
indicator = "#00ff00"
separator = "#123456"

[ui]
panel = "#333333"
"##;
        let yaml = r##"
background: "#102030"
foreground: white
cursor: cell-foreground
split-divider: "#abc"
palette:
  1: "#ff0000"
  255: "#010203"
search:
  selected-background: cell-background
tab-bar:
  indicator: "#00ff00"
  separator: "#123456"
ui:
  panel: "#333333"
"##;
        let json = r##"{"background": "#102030", "foreground": "white", "cursor": "cell-foreground",
            "split-divider": "#abc", "palette": {"1": "#ff0000", "255": "#010203"},
            "search": {"selected-background": "cell-background"}, "tab-bar": {"indicator": "#00ff00", "separator": "#123456"},
            "ui": {"panel": "#333333", "accent": null}}"##;
        let jsonc = r##"{
            // The base.
            "background": "#102030", "foreground": "white", "cursor": "cell-foreground",
            "split-divider": "#abc", /* the palette */ "palette": {"1": "#ff0000", "255": "#010203",},
            "search": {"selected-background": "cell-background"}, "tab-bar": {"indicator": "#00ff00", "separator": "#123456"},
            "ui": {"panel": "#333333"},
        }"##;
        let scheme = parse("toml", toml.as_bytes()).unwrap();
        let mut palette = theme::palette();
        (palette[1], palette[255]) = (rgb(0xff0000), rgb(0x010203));
        let expected = Scheme {
            background: rgb(0x102030),
            foreground: rgb(0xffffff),
            palette,
            cursor: Some(TerminalColor::CellForeground),
            split_divider: Some(rgb(0xaabbcc)),
            search: Search { selected_background: TerminalColor::CellBackground, ..Search::default() },
            tab_bar: TabBar { indicator: Some(rgb(0x00ff00)), separator: Some(rgb(0x123456)), ..TabBar::default() },
            ui: Ui { panel: Some(rgb(0x333333)), ..Ui::default() },
            ..Scheme::default()
        };
        assert_eq!(scheme, expected);
        for (extension, text) in [("yaml", yaml), ("yml", yaml), ("json", json), ("jsonc", jsonc)] {
            assert_eq!(parse(extension, text.as_bytes()), Ok(expected.clone()), "{extension}");
        }
    }

    // A theme that sets nothing has tapust's colors.
    #[test]
    fn an_empty_theme_is_the_default() {
        for (extension, text) in [("toml", ""), ("yaml", ""), ("json", "{}"), ("jsonc", "{ /* none */ }")] {
            assert_eq!(parse(extension, text.as_bytes()), Ok(Scheme::default()), "{extension}");
        }
    }

    // What cannot be read is said where it is, by line and column.
    #[test]
    fn errors_say_where_they_are() {
        let unknown = |at, list: &str| {
            (Some(at), format!("unknown field `bogus`, expected one of {}", list))
        };
        let quoted = "`background`, `foreground`, `palette`, `cursor`, `cursor-text`, `selection-foreground`, \
            `selection-background`, `split-divider`, `unfocused-split-fill`, `search`, `tab-bar`, `ui`";
        assert_eq!(fails("toml", "background = \"#123456\"\nbogus = 1\n"), unknown((2, 1), quoted));
        assert_eq!(fails("yaml", "background: \"#123456\"\nbogus: 1\n"), unknown((2, 1), &quoted.replace('`', "")));
        assert_eq!(fails("json", "{\"background\": \"#123456\",\n \"bogus\": 1}"), unknown((2, 8), quoted));
        let invalid = |at| (Some(at), "invalid color \"nope\"".to_owned());
        assert_eq!(fails("toml", "[ui]\naccent = \"nope\"\n"), invalid((2, 10)));
        assert_eq!(fails("yaml", "ui:\n  accent: nope\n"), invalid((2, 11)));
        assert_eq!(fails("json", "{\"ui\": {\"accent\": \"nope\"}}"), invalid((1, 25)));
        assert_eq!(fails("jsonc", "// a\n{\"ui\": {\"accent\": \"nope\"}}"), invalid((2, 25)));
        assert_eq!(
            fails("yaml", "palette:\n  0: \"#000000\"\n  300: \"#000000\"\n"),
            (Some((3, 3)), "invalid value: integer `300`, expected a palette index from 0 to 255".to_owned())
        );
        assert_eq!(fails("toml", "background = \n").0, Some((1, 14)));
        assert_eq!(fails("json", "{\"background\": ").0, Some((1, 15)));
        assert_eq!(parse("toml", b"a = 1\n\xff").unwrap_err(), Failure { at: Some((2, 1)), message: "it is not UTF-8".to_owned() });
        assert_eq!(fails("ini", "").1, "the file must end in .toml, .yaml, .yml, .json, .jsonc");
    }

    #[test]
    fn colors_read_as_ghosttys_rgb_parse() {
        for (text, v) in [
            ("#102030", 0x102030),
            ("102030", 0x102030),
            ("#fff", 0xffffff),
            ("#345", 0x334455),
            ("abc", 0xaabbcc),
            ("#123456789", 0x124578),
            ("#1234abcdef01", 0x12abee),
            ("rgb:f/80/abc", 0xff80ab),
            ("rgbi:1/0.5/0", 0xff7f00),
            ("black", 0),
            ("Ghost White", 0xf8f8ff),
            ("  red\t", 0xff0000),
            ("DarkSlateGray", 0x2f4f4f),
        ] {
            assert_eq!(parse_rgb(text), Some(rgb(v)), "{text:?}");
        }
        let bad = ["", "#12", "#ggg", "12345", "rgb:1/2", "rgbi:2/0/0", "notacolor", "rgb:12345/0/0", "#\u{e9}\u{e9}"];
        for bad in bad {
            assert_eq!(parse_rgb(bad), None, "{bad:?}");
        }
    }

    // A JSONC comment's slashes in a string stay, and a comma before a
    // closing bracket goes even with a comment between.
    #[test]
    fn jsonc_comments_and_trailing_commas_become_spaces() {
        let text = "{\"a\": \"// not /* a comment\", // one\n\"b\": [1, 2, /* x */ ], \"c\": \"\\\"//\",\n}";
        let json = jsonc_to_json(text);
        assert_eq!(json.len(), text.len());
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value, serde_json::json!({"a": "// not /* a comment", "b": [1, 2], "c": "\"//"}));
    }
}
