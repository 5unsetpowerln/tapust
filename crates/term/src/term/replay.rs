//! The terminal's state as the escape sequences that rebuild it: fed to a
//! new terminal of the same size, they give it the same scrollback and
//! screens, cursor, pen, saved cursors, modes, colors, title and working
//! directory. A pane that moves to another terminal (into tmux, or back
//! into tapust) starts there from them.
//!
//! The semantic marks of OSC 133 and a synchronized update are not part of
//! it, and neither is what the terminal does not keep (a hyperlink's own
//! id, the keyboard protocols).

use std::io::Write as _;

use super::{Charset, Term, default_tabs, local_hostname};
use crate::cell::{Attrs, Cell, Color, Style, Underline, Width};
use crate::grid::Grid;
use crate::{CursorShape, MouseEncoding, MouseMode, Rgb};

impl Term {
    /// The bytes that rebuild this terminal in a new one of the same size.
    pub fn replay(&self) -> Vec<u8> {
        let mut w = Writer { term: self, out: Vec::new(), style: Style::DEFAULT, link: 0 };
        // A known start, whatever the terminal showed before.
        w.out.extend_from_slice(b"\x1bc");
        let primary = if self.alt_active { &self.other } else { &self.grid };
        // The scrollback goes up off the screen as its lines are printed.
        let lines = primary.hist_len() + self.rows;
        let mut continued = false;
        for line in 0..lines {
            continued = w.row(primary, primary.line_slot(line), continued);
            if !continued && line + 1 < lines {
                w.set_style(Style::DEFAULT);
                w.out.extend_from_slice(b"\r\n");
            }
        }
        if self.alt_active {
            // 1049 saves the cursor that leaving the screen restores.
            match &self.saved[0] {
                Some(saved) => {
                    w.saved_state(primary, saved);
                    w.out.extend_from_slice(b"\x1b[?1049h");
                    w.default_state();
                }
                None => w.out.extend_from_slice(b"\x1b[?1047h"),
            }
            let mut continued = false;
            for y in 0..self.rows {
                if !continued {
                    w.set_style(Style::DEFAULT);
                    write!(w.out, "\x1b[{}H", y + 1).unwrap();
                }
                continued = w.row(&self.grid, self.grid.slot(y), continued) && y + 1 < self.rows;
            }
        }
        if let Some(saved) = &self.saved[self.alt_active as usize] {
            w.saved_state(&self.grid, saved);
            w.out.extend_from_slice(b"\x1b7");
            w.default_state();
        }
        w.colors();
        w.place_final();
        w.modes();
        w.set_style(self.pen.style());
        w.set_link((self.tpl >> Cell::LINK_SHIFT) as u16);
        w.out
    }
}

/// The bytes written so far and the pen and hyperlink they leave.
struct Writer<'a> {
    term: &'a Term,
    out: Vec<u8>,
    style: Style,
    link: u16,
}

/// Whether a cell shows nothing: no content, the default style, no link.
fn blank(c: Cell) -> bool {
    c.codepoint() == 0 && c.width() == Width::Narrow && c.style().0 == 0 && c.link().is_none()
}

impl Writer<'_> {
    /// Writes row `slot` of `grid` from its first column, where the cursor
    /// is; `continued` tells that the row before wrapped into this one, so
    /// that its first cell has to be printed for the wrap to happen.
    /// Returns whether this row wraps into the next one.
    fn row(&mut self, grid: &Grid, slot: usize, continued: bool) -> bool {
        let cells = grid.slot_cells(slot);
        let meta = grid.slot_meta(slot);
        let cols = cells.len();
        let wrapped = meta.wrapped;
        // A wrapped row is printed to its end, for the next print to wrap.
        let end = if wrapped { cols } else { cells.iter().rposition(|&c| !blank(c)).map_or(0, |i| i + 1) };
        let mut x = 0;
        while x < end {
            let c = cells[x];
            match c.width() {
                // Printed with the wide character before it.
                Width::SpacerTail => x += 1,
                // A wide character that did not fit: printing it on the
                // next row wraps it again.
                Width::SpacerHead => x += 1,
                _ if c.codepoint() != 0 => {
                    self.set_style(*self.term.styles.get(c.style()));
                    self.set_link(c.link().map_or(0, |l| l.0.get()));
                    match meta.grapheme(x as u16).filter(|_| c.has_grapheme()) {
                        Some(cluster) => self.out.extend_from_slice(cluster.as_bytes()),
                        None => self.put_char(c),
                    }
                    x += 1;
                }
                _ => {
                    // Empty cells: the run with the same style.
                    let run = cells[x..end].iter().take_while(|&&d| d.codepoint() == 0 && d.width() == Width::Narrow);
                    let n = run.take_while(|&&d| d.style() == c.style()).count();
                    let style = *self.term.styles.get(c.style());
                    // Moving the cursor does not print: the first cell of a
                    // continued row and the end of a wrapped one are spaces.
                    if (continued && x == 0) || (wrapped && x + n == cols) {
                        self.set_style(style);
                        self.set_link(0);
                        self.out.extend(std::iter::repeat_n(b' ', n));
                    } else {
                        if style != Style::DEFAULT {
                            // ECH erases with the pen's background, as the
                            // terminal erased these cells.
                            self.set_style(style);
                            write!(self.out, "\x1b[{n}X").unwrap();
                        }
                        write!(self.out, "\x1b[{n}C").unwrap();
                    }
                    x += n;
                }
            }
        }
        wrapped
    }

    fn put_char(&mut self, c: Cell) {
        let ch = c.char().unwrap_or(' ');
        let mut buf = [0; 4];
        self.out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
    }

    fn set_style(&mut self, style: Style) {
        if style == self.style {
            return;
        }
        self.style = style;
        let mut sgr = String::from("\x1b[0");
        for (flag, code) in [
            (Attrs::BOLD, "1"),
            (Attrs::DIM, "2"),
            (Attrs::ITALIC, "3"),
            (Attrs::BLINK, "5"),
            (Attrs::INVERSE, "7"),
            (Attrs::HIDDEN, "8"),
            (Attrs::STRIKE, "9"),
            (Attrs::OVERLINE, "53"),
        ] {
            if style.attrs.contains(flag) {
                sgr.push(';');
                sgr.push_str(code);
            }
        }
        sgr.push_str(match style.underline {
            Underline::None => "",
            Underline::Single => ";4",
            Underline::Double => ";4:2",
            Underline::Curly => ";4:3",
            Underline::Dotted => ";4:4",
            Underline::Dashed => ";4:5",
        });
        color(&mut sgr, style.fg, 30, 90, 38);
        color(&mut sgr, style.bg, 40, 100, 48);
        match style.underline_color {
            Color::Default => {}
            Color::Indexed(i) => sgr.push_str(&format!(";58;5;{i}")),
            Color::Rgb(r, g, b) => sgr.push_str(&format!(";58;2;{r};{g};{b}")),
        }
        sgr.push('m');
        self.out.extend_from_slice(sgr.as_bytes());
    }

    /// Starts the hyperlink `link` (0: none). The link's own id is not
    /// kept, so its number stands for it: the cells of one link stay one.
    fn set_link(&mut self, link: u16) {
        if link == self.link {
            return;
        }
        let uri = self.term.links.uri(link).filter(|_| link != 0);
        self.link = if uri.is_some() { link } else { 0 };
        match uri {
            Some(uri) => write!(self.out, "\x1b]8;id=tapust-{link};{}\x1b\\", printable(uri)).unwrap(),
            None => self.out.extend_from_slice(b"\x1b]8;;\x1b\\"),
        }
    }

    /// The pen, character sets, origin mode and cursor a DECSC saved, for
    /// DECSC or 1049 to save again.
    fn saved_state(&mut self, grid: &Grid, saved: &super::Saved) {
        if saved.origin {
            // The scrolling region is still the whole screen.
            self.out.extend_from_slice(b"\x1b[?6h");
        }
        self.place(grid, saved.x, saved.y, saved.pending_wrap, 0);
        self.set_style(saved.pen.style());
        self.charsets(&saved.charsets, saved.gl);
    }

    /// Back to what printing the rows assumes after `saved_state`.
    fn default_state(&mut self) {
        self.out.extend_from_slice(b"\x1b[?6l\x1b(B\x1b)B\x1b*B\x1b+B\x0f");
    }

    /// Moves the cursor to (`x`, `y`) of `grid`, `top` being the first row
    /// of the origin; a wrap that waits there is made by printing the last
    /// character again.
    fn place(&mut self, grid: &Grid, x: usize, y: usize, pending_wrap: bool, top: usize) {
        let row = y.saturating_sub(top) + 1;
        let cells = grid.slot_cells(grid.slot(y));
        let cols = cells.len();
        let last = match cells.get(x) {
            Some(c) if c.width() == Width::SpacerTail && x > 0 => x - 1,
            _ => x,
        };
        let c = cells.get(last).copied().unwrap_or(Cell::EMPTY);
        if pending_wrap && x + 1 == cols && c.codepoint() != 0 {
            write!(self.out, "\x1b[{row};{}H", last + 1).unwrap();
            self.set_style(*self.term.styles.get(c.style()));
            self.set_link(c.link().map_or(0, |l| l.0.get()));
            match grid.slot_meta(grid.slot(y)).grapheme(last as u16).filter(|_| c.has_grapheme()) {
                Some(cluster) => self.out.extend_from_slice(cluster.as_bytes()),
                None => self.put_char(c),
            }
        } else {
            write!(self.out, "\x1b[{row};{}H", x + 1).unwrap();
        }
    }

    fn charsets(&mut self, sets: &[Charset; 4], gl: u8) {
        for (intermediate, set) in b"()*+".iter().zip(sets) {
            let fin = if *set == Charset::DecSpecial { b'0' } else { b'B' };
            self.out.extend_from_slice(&[0x1b, *intermediate, fin]);
        }
        self.out.push(if gl == 1 { 0x0e } else { 0x0f });
    }

    /// The colors a program changed, the working directory and the title.
    fn colors(&mut self) {
        let t = self.term;
        let (palette, base) = (&t.palette, &t.base_palette);
        for (i, (c, b)) in palette.indexed.iter().zip(&base.indexed).enumerate() {
            if c != b {
                write!(self.out, "\x1b]4;{i};{}\x1b\\", rgb(*c)).unwrap();
            }
        }
        for (code, c, b) in [(10, palette.foreground, base.foreground), (11, palette.background, base.background)] {
            if c != b {
                write!(self.out, "\x1b]{code};{}\x1b\\", rgb(c)).unwrap();
            }
        }
        if palette.cursor != base.cursor {
            match palette.cursor {
                Some(c) => write!(self.out, "\x1b]12;{}\x1b\\", rgb(c)).unwrap(),
                None => self.out.extend_from_slice(b"\x1b]112\x1b\\"),
            }
        }
        if let Some(cwd) = &t.cwd {
            write!(self.out, "\x1b]7;file://{}{}\x1b\\", local_hostname(), file_url_path(cwd)).unwrap();
        }
        if t.seen_title {
            write!(self.out, "\x1b]2;{}\x1b\\", printable(&t.title)).unwrap();
        }
    }

    /// The tab stops, the scrolling region, origin mode, the cursor and the
    /// character sets of the active screen.
    fn place_final(&mut self) {
        let t = self.term;
        if t.tabs != default_tabs(t.cols) {
            self.out.extend_from_slice(b"\x1b[3g");
            for x in t.tabs.iter().enumerate().filter_map(|(x, &stop)| stop.then_some(x)) {
                write!(self.out, "\x1b[{}G\x1bH", x + 1).unwrap();
            }
        }
        if (t.top, t.bottom) != (0, t.rows - 1) {
            write!(self.out, "\x1b[{};{}r", t.top + 1, t.bottom + 1).unwrap();
        }
        if t.origin {
            self.out.extend_from_slice(b"\x1b[?6h");
        }
        let top = if t.origin { t.top } else { 0 };
        self.place(&t.grid, t.x, t.y, t.pending_wrap, top);
        self.charsets(&t.charsets, t.gl);
    }

    fn modes(&mut self) {
        let t = self.term;
        let m = &t.modes;
        let mut set = |on: bool, seq: &str| {
            if on {
                self.out.extend_from_slice(seq.as_bytes());
            }
        };
        set(t.insert, "\x1b[4h");
        set(t.lnm, "\x1b[20h");
        set(!t.autowrap, "\x1b[?7l");
        set(m.app_cursor, "\x1b[?1h");
        set(m.reverse_video, "\x1b[?5h");
        set(m.app_keypad, "\x1b=");
        set(m.focus_events, "\x1b[?1004h");
        set(!m.alternate_scroll, "\x1b[?1007l");
        set(m.bracketed_paste, "\x1b[?2004h");
        set(!t.cursor_visible, "\x1b[?25l");
        let mouse = match m.mouse_mode {
            MouseMode::None => "",
            MouseMode::X10 => "\x1b[?9h",
            MouseMode::Normal => "\x1b[?1000h",
            MouseMode::ButtonMotion => "\x1b[?1002h",
            MouseMode::AnyMotion => "\x1b[?1003h",
        };
        let encoding = match m.mouse_encoding {
            MouseEncoding::Default => "",
            MouseEncoding::Utf8 => "\x1b[?1005h",
            MouseEncoding::Sgr => "\x1b[?1006h",
            MouseEncoding::Urxvt => "\x1b[?1015h",
            MouseEncoding::SgrPixels => "\x1b[?1016h",
        };
        self.out.extend_from_slice(mouse.as_bytes());
        self.out.extend_from_slice(encoding.as_bytes());
        if !t.cursor_is_default {
            let n = match (t.cursor_shape, t.cursor_blink) {
                (CursorShape::Block | CursorShape::BlockHollow, true) => 1,
                (CursorShape::Block | CursorShape::BlockHollow, false) => 2,
                (CursorShape::Underline, true) => 3,
                (CursorShape::Underline, false) => 4,
                (CursorShape::Bar, true) => 5,
                (CursorShape::Bar, false) => 6,
            };
            write!(self.out, "\x1b[{n} q").unwrap();
        } else if t.default_cursor.1.is_none() && !t.cursor_blink {
            // DEC mode 12 stopped the default cursor's blinking.
            self.out.extend_from_slice(b"\x1b[?12l");
        }
    }
}

/// SGR's parameters for `c` as the foreground (30, 90, 38) or the
/// background (40, 100, 48).
fn color(sgr: &mut String, c: Color, base: u16, bright: u16, extended: u16) {
    match c {
        Color::Default => {}
        Color::Indexed(i) if i < 8 => sgr.push_str(&format!(";{}", base + i as u16)),
        Color::Indexed(i) if i < 16 => sgr.push_str(&format!(";{}", bright + i as u16 - 8)),
        Color::Indexed(i) => sgr.push_str(&format!(";{extended};5;{i}")),
        Color::Rgb(r, g, b) => sgr.push_str(&format!(";{extended};2;{r};{g};{b}")),
    }
}

fn rgb(c: Rgb) -> String {
    format!("rgb:{:02x}/{:02x}/{:02x}", c.r, c.g, c.b)
}

/// `s` without the control characters that would end the OSC string.
fn printable(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

/// The path of a file URL for `dir`, with what is not a path character
/// percent-encoded (and on Windows, `C:\dir` as `/C:/dir`).
fn file_url_path(dir: &str) -> String {
    let dir = if cfg!(windows) { format!("/{}", dir.replace('\\', "/")) } else { dir.to_owned() };
    let mut out = String::new();
    for b in dir.bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~:".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::local_hostname;
    use crate::Terminal;

    fn term(cols: u16, rows: u16, input: &[u8]) -> Terminal {
        let mut t = Terminal::new(cols, rows, 1000);
        t.feed(input);
        t
    }

    /// A new terminal of the same size fed with `t`'s replay.
    fn copy(t: &Terminal) -> Terminal {
        let mut u = Terminal::new(t.cols(), t.rows(), 1000);
        u.feed(&t.replay());
        u
    }

    /// What the replay carries, as text to compare.
    fn state(t: &Terminal) -> String {
        let s = &t.term;
        let mut out = String::new();
        let (primary, alternate) = if s.alt_active { (&s.other, &s.grid) } else { (&s.grid, &s.other) };
        for (grid, name) in [(primary, "primary"), (alternate, "alternate")] {
            out.push_str(&format!("{name}: {} history lines\n", grid.hist_len()));
            for line in 0..grid.hist_len() + s.rows {
                let slot = grid.line_slot(line);
                let meta = grid.slot_meta(slot);
                out.push_str(&format!("{line}{} |", if meta.wrapped { " wrapped" } else { "" }));
                for (x, c) in grid.slot_cells(slot).iter().enumerate() {
                    if super::blank(*c) {
                        continue;
                    }
                    let text = match meta.grapheme(x as u16).filter(|_| c.has_grapheme()) {
                        Some(cluster) => cluster.to_owned(),
                        None => c.char().map(String::from).unwrap_or_default(),
                    };
                    let link = c.link().and_then(|l| s.links.uri(l.0.get()));
                    out.push_str(&format!(" {x}:{text:?}:{:?}:{:?}:{link:?}", c.width(), s.styles.get(c.style())));
                }
                out.push('\n');
            }
        }
        out.push_str(&format!(
            "cursor {} {} wrap {} pen {:?} link {:?}\n",
            s.x,
            s.y,
            s.pending_wrap,
            s.pen.style(),
            s.links.uri((s.tpl >> crate::cell::Cell::LINK_SHIFT) as u16)
        ));
        out.push_str(&format!(
            "charsets {:?} {} insert {} autowrap {} origin {} lnm {}\n",
            s.charsets, s.gl, s.insert, s.autowrap, s.origin, s.lnm
        ));
        let modes = crate::Modes { sync_update: false, ..s.modes };
        out.push_str(&format!("{modes:?} alt {}\n", s.alt_active));
        out.push_str(&format!(
            "cursor visible {} {:?} blink {} default {}\n",
            s.cursor_visible, s.cursor_shape, s.cursor_blink, s.cursor_is_default
        ));
        let tabs: Vec<usize> = s.tabs.iter().enumerate().filter_map(|(x, &stop)| stop.then_some(x)).collect();
        out.push_str(&format!("region {} {} tabs {tabs:?}\n", s.top, s.bottom));
        for (i, saved) in s.saved.iter().enumerate() {
            let saved = saved.clone().unwrap_or_default();
            out.push_str(&format!(
                "saved {i}: {} {} wrap {} {:?} {:?} {} origin {}\n",
                saved.x,
                saved.y,
                saved.pending_wrap,
                saved.pen.style(),
                saved.charsets,
                saved.gl,
                saved.origin
            ));
        }
        out.push_str(&format!("title {:?} seen {} cwd {:?}\n", s.title, s.seen_title, s.cwd));
        out.push_str(&format!("palette {:?}\n", s.palette == s.base_palette));
        out
    }

    /// `input` gives the same state through a replay, and so does more
    /// input after it.
    fn round_trip(cols: u16, rows: u16, input: &[u8], more: &[u8]) {
        let mut a = term(cols, rows, input);
        // The comparison sees what the input did.
        assert_ne!(state(&a), state(&Terminal::new(cols, rows, 1000)));
        let mut b = copy(&a);
        assert_eq!(state(&b), state(&a));
        assert_eq!(b.term.palette, a.term.palette);
        a.feed(more);
        b.feed(more);
        assert_eq!(state(&b), state(&a));
    }

    #[test]
    fn styles_and_colors() {
        let input = concat!(
            "plain \x1b[1mbold\x1b[0m \x1b[2mdim\x1b[22m \x1b[3mitalic\x1b[23m \x1b[5mblink\x1b[25m\r\n",
            "\x1b[7minverse\x1b[27m \x1b[8mhidden\x1b[28m \x1b[9mstrike\x1b[29m \x1b[53mover\x1b[55m\r\n",
            "\x1b[31mred\x1b[94mbright\x1b[38;5;200mcube\x1b[38;2;1;2;3mrgb\x1b[39m",
            "\x1b[42mgreen\x1b[103mbright\x1b[48;5;17mcube\x1b[48;2;250;128;0mrgb\x1b[49m\r\n",
            "\x1b[4msingle\x1b[4:2mdouble\x1b[4:3mcurly\x1b[4:4mdotted\x1b[4:5mdashed\x1b[24m",
            "\x1b[4;58;5;33mindexed\x1b[58;2;9;8;7mrgb\x1b[59;24m\r\n",
            "\x1b[1;3;31;48;2;5;6;7mstill on",
        );
        round_trip(80, 8, input.as_bytes(), b" and more\r\nnext");
    }

    #[test]
    fn wide_characters_and_clusters() {
        let input = "\u{65e5}\u{672c}\u{8a9e} e\u{301} \u{1f1ef}\u{1f1f5} \u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} \u{1f44d}\u{1f3fd}\r\n12345678\u{65e5}";
        // The last wide character does not fit in 9 columns and wraps.
        round_trip(9, 6, input.as_bytes(), "\u{8a9e}x".as_bytes());
    }

    #[test]
    fn wrapped_lines_and_history() {
        let mut input = String::new();
        for i in 0..60 {
            input.push_str(&format!("line {i} {}\r\n", "x".repeat(i % 25)));
        }
        input.push_str("the last one wraps over the end of its row");
        round_trip(20, 5, input.as_bytes(), b"\r\nnew");
    }

    #[test]
    fn erased_cells_keep_their_background() {
        let input = "\x1b[44m\x1b[2J\x1b[Hblue\x1b[0m a \x1b[41m\x1b[5X\x1b[5C b\x1b[0m\r\nend\x1b[42m\x1b[K";
        round_trip(30, 4, input.as_bytes(), b"\x1b[0m!");
    }

    #[test]
    fn hyperlinks() {
        let input = "\x1b]8;;https://a.example/\x1b\\one\x1b]8;;\x1b\\ \x1b]8;id=x;https://b.example/\x1b\\two\x1b]8;;\x1b\\ \x1b]8;id=x;https://b.example/\x1b\\too\x1b]8;;\x1b\\ \x1b]8;;https://c.example/\x1b\\open";
        round_trip(40, 3, input.as_bytes(), b" still");
    }

    #[test]
    fn alternate_screen_and_saved_cursors() {
        let input = concat!(
            "shell prompt $ vim\r\n",
            "\x1b[1;31m\x1b[3;5H\x1b7\x1b[0m\x1b[?1049h\x1b[Hfile contents\r\n~\r\n~\x1b[2;3H\x1b[32m\x1b7\x1b[5;2H",
        );
        round_trip(30, 6, input.as_bytes(), b"\x1b8x\x1b[?1049lback\x1b8y");
        // Entered without saving the cursor.
        round_trip(30, 6, b"one\r\ntwo\x1b[?1047halt\x1b[3;3H", b"\x1b[?1047lprimary");
    }

    #[test]
    fn region_origin_tabs_and_charsets() {
        let input = "\x1b[3g\x1b[5G\x1bH\x1b[13G\x1bH\x1b[1G\ta\tb\x1b[2;5r\x1b[?6h\x1b[2;3H\x1b(0lqk\x1b)0\x0e";
        round_trip(20, 6, input.as_bytes(), b"lqk\x0fq\r\n\n\n\n\nscrolled\x1b[?6l\x1b[Habs");
    }

    #[test]
    fn modes_and_cursor() {
        let input = "\x1b[4h\x1b[20h\x1b[?1h\x1b[?5h\x1b=\x1b[?1004h\x1b[?1007l\x1b[?2004h\x1b[?1002h\x1b[?1006h\x1b[5 q\x1b[?25ltext";
        round_trip(20, 4, input.as_bytes(), b"ins\x1b[1Gx");
        round_trip(20, 4, b"\x1b[?7l\x1b[?12lno wrap here, too long for the row", b"!");
        round_trip(20, 4, b"\x1b[?1000h\x1b[?1015h\x1b[4 q", b"");
    }

    #[test]
    fn a_wrap_waiting_at_the_end_of_the_row() {
        round_trip(10, 3, b"\x1b[3;1H0123456789", b"wrapped");
        round_trip(10, 3, "\x1b[3;1H01234567\u{65e5}".as_bytes(), b"wrapped");
    }

    #[test]
    fn colors_title_and_directory() {
        let cwd = format!("\x1b]7;file://{}/tmp/a%20dir\x07", local_hostname());
        let input = format!("\x1b]4;1;rgb:12/34/56\x07\x1b]10;rgb:ff/ff/00\x07\x1b]11;#102030\x07\x1b]12;rgb:00/ff/00\x07{cwd}\x1b]2;my title\x07x");
        round_trip(20, 3, input.as_bytes(), b"y");
        // The directory is the title while no program set one.
        round_trip(20, 3, cwd.as_bytes(), b"");
    }
}
