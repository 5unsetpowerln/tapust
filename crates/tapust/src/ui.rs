//! The window's own interface, drawn as kitty and alacritty draw theirs:
//! text in the terminal font's cells over plain backgrounds, and lines and
//! bars as rectangles. Each widget records where it is, so that a click
//! finds what it hit in the last frame.

use std::sync::Arc;

use mux::PaneId;
use render::frame::{BOLD, Frame, FrameCell, Grid, Image, Pixels, Rect, WIDE};
use term::Rgb;

use crate::config::Config;
use crate::edit::LineEdit;
use crate::surface::Overlays;

pub type Color = [u8; 4];

/// The interface's colors: the theme's, or mixed from the terminal's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Colors {
    pub bg: Color,
    pub fg: Color,
    /// Secondary text.
    pub dim: Color,
    /// The tab bar's background, and the tabs not selected.
    pub bar: Color,
    /// The selected tab's background and title.
    pub tab_bg: Color,
    pub tab_fg: Color,
    /// The titles of the tabs not selected.
    pub tab_dim: Color,
    /// The line under the selected tab.
    pub tab_indicator: Color,
    /// The title of a tab that rang its bell.
    pub tab_attention: Color,
    /// The line between two tabs.
    pub tab_separator: Color,
    /// A box's background.
    pub panel: Color,
    /// A selected row or a focused button.
    pub selected: Color,
    pub border: Color,
    /// The lines between the panes.
    pub divider: Color,
    pub accent: Color,
    pub danger: Color,
    pub success: Color,
}

fn rgb(c: Rgb) -> Color {
    [c.r, c.g, c.b, 255]
}

/// `a` moved `t` of the way to `b`.
fn mix(a: Color, b: Color, t: f64) -> Color {
    let m = |x: u8, y: u8| (f64::from(x) + (f64::from(y) - f64::from(x)) * t).round() as u8;
    [m(a[0], b[0]), m(a[1], b[1]), m(a[2], b[2]), 255]
}

impl Colors {
    pub fn new(config: &Config) -> Colors {
        let s = &config.scheme;
        let (base_bg, base_fg) = (rgb(s.background), rgb(s.foreground));
        let or = |set: Option<Rgb>, unset: Color| set.map_or(unset, rgb);
        let (ui, tab) = (&s.ui, &s.tab_bar);
        let (bg, fg) = (or(ui.background, base_bg), or(ui.foreground, base_fg));
        let dim = or(ui.dim_foreground, mix(base_bg, base_fg, 0.55));
        let panel = or(ui.panel, mix(base_bg, base_fg, 0.10));
        let divider = or(s.split_divider, mix(base_bg, base_fg, 0.30));
        let accent = or(ui.accent, rgb(s.palette[4]));
        let danger = or(ui.error, rgb(s.palette[1]));
        let border = or(ui.border, divider);
        Colors {
            bg,
            fg,
            dim,
            bar: or(tab.background, mix(base_bg, base_fg, 0.06)),
            tab_bg: or(tab.active_background, bg),
            tab_fg: or(tab.active_foreground, fg),
            tab_dim: or(tab.inactive_foreground, dim),
            tab_indicator: or(tab.indicator, accent),
            tab_attention: or(tab.attention, danger),
            tab_separator: or(tab.separator, border),
            panel,
            selected: or(ui.selection, mix(panel, base_fg, 0.18)),
            border,
            divider,
            accent,
            danger,
            success: or(ui.success, rgb(s.palette[2])),
        }
    }

    pub fn with_alpha(color: Color, alpha: f64) -> Color {
        [color[0], color[1], color[2], (alpha.clamp(0.0, 1.0) * 255.0).round() as u8]
    }
}

/// Something a click or the pointer can hit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    /// A tab, by its place in the bar, and its close button.
    Tab(usize),
    TabClose(usize),
    /// The tab bar outside the tabs.
    TabBar,
    /// A row of the open list or menu.
    Row(usize),
    /// A button of the open dialog.
    Button(usize),
    /// The open dialog's or list's entry.
    Entry,
    /// Inside the open box, on nothing that takes a click.
    Inside,
    SearchEntry(PaneId),
    SearchUp(PaneId),
    SearchDown(PaneId),
    SearchClose(PaneId),
    BannerClose(PaneId),
    DragHandle(PaneId),
    Scrollbar(PaneId),
}

/// A frame of the interface and what its widgets cover. The renderer draws
/// the grids' backgrounds, then their text, then the rectangles: a
/// rectangle is for lines and bars over the text, never a background.
pub struct Canvas {
    pub frame: Frame,
    /// What goes under the interface and over the panes: the veils of the
    /// unfocused splits, drawn in a pass of their own.
    pub under: Frame,
    pub cell: (u32, u32),
    hits: Vec<((i32, i32, u32, u32), Hit)>,
}

/// The cells `text` takes.
pub fn width(text: &str) -> usize {
    text.chars().map(term::char_width).sum()
}

/// `text` cut to `cols` cells, ending with an ellipsis when cut.
pub fn truncate(text: &str, cols: usize) -> String {
    if width(text) <= cols {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = term::char_width(c);
        if used + w + 1 > cols {
            break;
        }
        out.push(c);
        used += w;
    }
    if cols > 0 {
        out.push('\u{2026}');
    }
    out
}

/// `text` broken into lines of at most `cols` cells, at spaces where it can.
pub fn wrap(text: &str, cols: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        for word in paragraph.split(' ') {
            let sep = usize::from(!line.is_empty());
            if !line.is_empty() && width(&line) + sep + width(word) > cols {
                lines.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            let mut rest = word;
            // A word longer than a line breaks anywhere.
            while width(rest) > cols && cols > 0 {
                let mut taken = 0;
                let cut = rest.char_indices().find(|&(_, c)| {
                    taken += term::char_width(c);
                    taken > cols
                });
                let at = cut.map_or(rest.len(), |(i, _)| i);
                line.push_str(&rest[..at]);
                lines.push(std::mem::take(&mut line));
                rest = &rest[at..];
            }
            line.push_str(rest);
        }
        lines.push(line);
    }
    lines
}

impl Canvas {
    pub fn new(cell: (u32, u32)) -> Canvas {
        Canvas { frame: Frame::new([0; 4], 255), under: Frame::new([0; 4], 255), cell, hits: Vec::new() }
    }

    /// An image with its top-left corner at (`x`, `y`), over the grids' text.
    pub fn image(&mut self, x: i32, y: i32, pixels: Arc<Pixels>) {
        self.frame.images.push(Image { x, y, pixels });
    }

    /// A grid of `cols` x `rows` cells at (`x`, `y`) in a box `pad` pixels
    /// wider on every side, filled with `bg`; returns its index.
    pub fn grid(&mut self, x: i32, y: i32, cols: u16, rows: u16, pad: u32, bg: Color) -> usize {
        let (cw, ch) = self.cell;
        let rect = (x - pad as i32, y - pad as i32, u32::from(cols) * cw + 2 * pad, u32::from(rows) * ch + 2 * pad);
        let id = self.frame.grids.len() as u32;
        let mut grid = Grid::new(id, rect, (x, y), (cols.max(1), rows.max(1)), bg);
        for row in 0..rows.max(1) {
            grid.row_mut(row).fill(FrameCell::blank(bg));
        }
        grid.mark_dirty();
        self.frame.grids.push(grid);
        self.frame.grids.len() - 1
    }

    /// Writes `text` from cell (`col`, `row`) of grid `grid`, cut at its end;
    /// returns the cells it took.
    pub fn text(&mut self, grid: usize, col: u16, row: u16, text: &str, fg: Color, bold: bool) -> u16 {
        let grid = &mut self.frame.grids[grid];
        if row >= grid.rows() {
            return 0;
        }
        let cols = usize::from(grid.cols());
        let cells = grid.row_mut(row);
        let mut x = usize::from(col);
        for c in text.chars() {
            let w = term::char_width(c);
            if w == 0 {
                continue;
            }
            if x + w > cols {
                break;
            }
            let bg = cells[x].bg;
            let flags = if bold { BOLD } else { 0 } | if w == 2 { WIDE } else { 0 };
            cells[x] = FrameCell { ch: c as u32, fg, flags, ..FrameCell::blank(bg) };
            if w == 2 {
                cells[x + 1] = FrameCell::blank(bg);
            }
            x += w;
        }
        (x - usize::from(col)) as u16
    }

    /// Paints cells `cols` wide from (`col`, `row`) with `bg`.
    pub fn fill(&mut self, grid: usize, col: u16, row: u16, cols: u16, bg: Color) {
        let grid = &mut self.frame.grids[grid];
        if row >= grid.rows() {
            return;
        }
        let end = usize::from(col.saturating_add(cols)).min(usize::from(grid.cols()));
        for cell in &mut grid.row_mut(row)[usize::from(col).min(end)..end] {
            cell.bg = bg;
        }
    }

    pub fn rect(&mut self, x: i32, y: i32, w: u32, h: u32, color: Color) {
        self.frame.rects.push(Rect { x, y, w, h, color });
    }

    /// A frame of `thickness` pixels inside the rectangle.
    pub fn border(&mut self, (x, y, w, h): (i32, i32, u32, u32), thickness: u32, color: Color) {
        self.rect(x, y, w, thickness, color);
        self.rect(x, y + h as i32 - thickness as i32, w, thickness, color);
        self.rect(x, y, thickness, h, color);
        self.rect(x + w as i32 - thickness as i32, y, thickness, h, color);
    }

    pub fn hit(&mut self, rect: (i32, i32, u32, u32), hit: Hit) {
        self.hits.push((rect, hit));
    }

    /// The rectangle of cells `cols` x `rows` from (`col`, `row`) of `grid`.
    pub fn cells_rect(&self, grid: usize, col: u16, row: u16, cols: u16, rows: u16) -> (i32, i32, u32, u32) {
        let g = &self.frame.grids[grid];
        let (cw, ch) = self.cell;
        (g.x + i32::from(col) * cw as i32, g.y + i32::from(row) * ch as i32, u32::from(cols) * cw, u32::from(rows) * ch)
    }

    /// What is at (`x`, `y`): the widget recorded last there, which is on top.
    pub fn hit_at(&self, x: f64, y: f64) -> Option<Hit> {
        let inside = |(rect, _): &&((i32, i32, u32, u32), Hit)| {
            let (rx, ry, w, h) = *rect;
            x >= f64::from(rx) && y >= f64::from(ry) && x < f64::from(rx) + f64::from(w) && y < f64::from(ry) + f64::from(h)
        };
        self.hits.iter().rev().find(inside).map(|&(_, hit)| hit)
    }
}

/// A tab as the bar shows it.
pub struct TabLabel {
    pub title: String,
    pub active: bool,
    /// The tab rang its bell while it was not selected.
    pub attention: bool,
}

/// How many tabs a bar `cols` cells wide shows at once: as libadwaita's
/// tab bar with its tabs expanded, they share the whole bar, down to 6
/// cells each, past which the bar scrolls.
pub fn tab_slots(cols: u16, tabs: usize) -> usize {
    tabs.clamp(1, usize::from((cols / 6).max(1)))
}

/// The tab bar: one row of tabs from the `first`, sharing the window's
/// whole width, each with its title and a close button, a line between
/// two; the selected one in the terminal's background with an accent line,
/// as kitty's tabs, on the edge next to the terminal (the top for a bar at
/// the `bottom`). Returns each shown tab's index and x range.
pub fn tab_bar(
    c: &mut Canvas,
    y: i32,
    bar_width: u32,
    bottom: bool,
    tabs: &[TabLabel],
    first: usize,
    colors: &Colors,
) -> Vec<(usize, (i32, i32))> {
    let (cw, ch) = c.cell;
    let cols = (bar_width / cw).max(1) as u16;
    c.hit((0, y, bar_width, ch), Hit::TabBar);
    let shown = tab_slots(cols, tabs.len());
    // The tabs share the bar's pixels as splits share a pane's (window.rs's
    // place): the line between two tabs is where a split's divider at the
    // same share is, the middle of two tabs on the middle of two panes.
    let edge = |slot: usize| match slot {
        _ if slot >= shown => bar_width as i32,
        _ => (f64::from(bar_width.saturating_sub(1)) * slot as f64 / shown as f64).round() as i32,
    };
    let mut ranges = Vec::new();
    for (slot, (i, tab)) in tabs.iter().enumerate().skip(first).take(shown).enumerate() {
        let (x0, x1) = (edge(slot), edge(slot + 1));
        let px = (x1 - x0) as u32;
        // Each tab is a grid of its whole cells, its background over all its
        // pixels: rectangles go over the text.
        let w = (px / cw).max(1) as u16;
        let bg = if tab.active { colors.tab_bg } else { colors.bar };
        let grid = c.grid(x0, y, w, 1, 0, bg);
        c.frame.grids[grid].pane = (x0, y, px, ch);
        let fg = match (tab.active, tab.attention) {
            (_, true) => colors.tab_attention,
            (true, false) => colors.tab_fg,
            (false, false) => colors.tab_dim,
        };
        let title = truncate(&tab.title, usize::from(w.saturating_sub(4)));
        let left = (w.saturating_sub(3).saturating_sub(width(&title) as u16)) / 2;
        c.text(grid, left.max(1), 0, &title, fg, tab.active);
        c.text(grid, w.saturating_sub(2), 0, "\u{d7}", colors.dim, false);
        if tab.active {
            let line = if bottom { y } else { y + ch as i32 - 2 };
            c.rect(x0, line, px, 2, colors.tab_indicator);
        }
        if slot > 0 {
            c.rect(x0, y + 3, 1, ch.saturating_sub(6), colors.tab_separator);
        }
        c.hit((x0, y, px, ch), Hit::Tab(i));
        let close = x0 + (i32::from(w) - 3) * cw as i32;
        c.hit((close, y, (x1 - close) as u32, ch), Hit::TabClose(i));
        ranges.push((i, (x0, x1)));
    }
    ranges
}

/// A row of a list: its title, a second line, its key label, and its icon
/// (`list_icon_size` square).
pub struct Row {
    pub title: String,
    pub subtitle: String,
    pub accel: String,
    pub emphasized: bool,
    pub icon: Option<Arc<Pixels>>,
}

/// The side of a list row's icon for cells of `cell` pixels: three
/// quarters of the row's two lines.
pub fn list_icon_size(cell: (u32, u32)) -> u32 {
    (2 * cell.1 * 3 / 4).max(1)
}

/// A box of `cols` x `rows` cells centered across the window at `top`, as
/// a modal dialog: its grid and its rectangle.
fn modal_box(c: &mut Canvas, size: (u32, u32), top: i32, cols: u16, rows: u16, colors: &Colors) -> usize {
    let (cw, ch) = c.cell;
    let pad = cw;
    let w = u32::from(cols) * cw + 2 * pad;
    let x = (size.0.saturating_sub(w) / 2) as i32 + pad as i32;
    let y = top + pad as i32;
    let grid = c.grid(x, y, cols, rows, pad, colors.panel);
    let rect = c.frame.grids[grid].pane;
    c.border(rect, 1, colors.border);
    c.hit(rect, Hit::Inside);
    let _ = ch;
    grid
}

/// An entry as a widget shows it: its text, what it shows while empty, and
/// whether it has the focus, which shows its cursor and selection.
struct EntryView<'a> {
    entry: &'a LineEdit,
    placeholder: &'a str,
    focused: bool,
}

/// An entry's text with its cursor and selection, on `row` of `grid`.
fn entry_line(c: &mut Canvas, grid: usize, row: u16, cols: u16, view: EntryView, colors: &Colors) {
    let EntryView { entry, placeholder, focused } = view;
    let text = entry.text();
    c.fill(grid, 0, row, cols, colors.bg);
    if text.is_empty() {
        c.text(grid, 1, row, placeholder, colors.dim, false);
    }
    // The text scrolls to keep the cursor in view.
    let cursor = entry.cursor_chars();
    let chars: Vec<char> = text.chars().collect();
    let avail = usize::from(cols.saturating_sub(2));
    let before: usize = chars[..cursor].iter().map(|&ch| term::char_width(ch)).sum();
    let mut skip = 0;
    let mut skipped_width = 0;
    while before - skipped_width > avail.saturating_sub(1) && skip < chars.len() {
        skipped_width += term::char_width(chars[skip]);
        skip += 1;
    }
    let shown: String = chars[skip..].iter().collect();
    c.text(grid, 1, row, &shown, colors.fg, false);
    let whole = c.cells_rect(grid, 0, row, cols, 1);
    c.hit(whole, Hit::Entry);
    if !focused {
        return;
    }
    if let Some(range) = entry.selection_chars() {
        let start: usize = chars[skip..range.start.max(skip)].iter().map(|&ch| term::char_width(ch)).sum();
        let len: usize = chars[range.start.max(skip)..range.end.max(skip)].iter().map(|&ch| term::char_width(ch)).sum();
        c.fill(grid, 1 + start as u16, row, len as u16, colors.selected);
    }
    let at = 1 + (before - skipped_width) as u16;
    let r = c.cells_rect(grid, at.min(cols - 1), row, 1, 1);
    c.rect(r.0, r.1, 2, r.3, colors.fg);
}

/// A list as a widget shows it: its entry, what the entry shows while
/// empty, the rows that match, the selected one and the first one shown,
/// and whether the rows keep a column for icons.
pub struct ListView<'a> {
    pub entry: &'a LineEdit,
    pub placeholder: &'a str,
    pub rows: &'a [Row],
    pub selected: Option<usize>,
    pub scroll: usize,
    pub icons: bool,
}

/// The command palette, the tab overview and the profile list: an entry
/// over the rows that match it, two lines each, the selected one
/// highlighted, each row's icon at its left. Shows the rows from `scroll`;
/// returns how many fit.
pub fn list(c: &mut Canvas, size: (u32, u32), view: &ListView, colors: &Colors) -> usize {
    let ListView { entry, placeholder, rows, selected, scroll, icons } = *view;
    let (cw, ch) = c.cell;
    let cols = ((size.0 / cw).saturating_sub(6)).min(90) as u16;
    let fit = ((size.1 / ch).saturating_sub(8) / 2).clamp(1, 12) as usize;
    let shown = rows.len().saturating_sub(scroll).min(fit);
    let height = 2 + 2 * fit.max(1) as u16;
    let top = (size.1 / 8) as i32;
    let grid = modal_box(c, size, top, cols, height, colors);
    entry_line(c, grid, 0, cols, EntryView { entry, placeholder, focused: true }, colors);
    // The icons' column and a blank one after it.
    let icon_cols = if icons { list_icon_size(c.cell).div_ceil(cw) as u16 + 1 } else { 0 };
    let text = 1 + icon_cols;
    for (n, row) in rows[scroll..scroll + shown].iter().enumerate() {
        let line = 2 + 2 * n as u16;
        if Some(scroll + n) == selected {
            c.fill(grid, 0, line, cols, colors.selected);
            c.fill(grid, 0, line + 1, cols, colors.selected);
        }
        if let Some(icon) = row.icon.as_ref().filter(|_| icons) {
            let (x, y, _, h) = c.cells_rect(grid, 1, line, 1, 2);
            c.image(x, y + (h as i32 - icon.height as i32) / 2, icon.clone());
        }
        let accel = width(&row.accel) as u16;
        let title_cols = cols.saturating_sub(accel + 2 + text);
        c.text(grid, text, line, &truncate(&row.title, usize::from(title_cols)), colors.fg, row.emphasized);
        c.text(grid, cols.saturating_sub(accel + 1), line, &row.accel, colors.dim, false);
        let subtitle_cols = cols.saturating_sub(1 + text);
        c.text(grid, text, line + 1, &truncate(&row.subtitle, usize::from(subtitle_cols)), colors.dim, false);
        let r = c.cells_rect(grid, 0, line, cols, 2);
        c.hit(r, Hit::Row(scroll + n));
    }
    if rows.is_empty() {
        c.text(grid, 1, 2, "No matches", colors.dim, false);
    }
    fit
}

/// A dialog's button.
pub struct ButtonLabel {
    pub label: String,
    /// Red for a destructive response, the accent for the suggested one.
    pub tone: Tone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Plain,
    Suggested,
    Destructive,
}

/// What a dialog shows.
pub struct DialogView<'a> {
    pub heading: &'a str,
    pub body: &'a str,
    /// Monospace text in a scrolled box (the errors, a paste), from `scroll`.
    pub text: Option<(&'a str, usize)>,
    pub entry: Option<&'a LineEdit>,
    pub buttons: &'a [ButtonLabel],
    pub focus: usize,
}

/// A dialog in the window's middle: the heading, the body, the text box or
/// the entry, the buttons at the bottom right. Returns how far the text box
/// scrolls.
pub fn dialog(c: &mut Canvas, size: (u32, u32), view: &DialogView, colors: &Colors) -> usize {
    let (cw, ch) = c.cell;
    let cols = ((size.0 / cw).saturating_sub(6)).min(70) as u16;
    let inner = usize::from(cols.saturating_sub(2));
    let body = if view.body.is_empty() { Vec::new() } else { wrap(view.body, inner) };
    // The text box wraps its lines, which an error's location makes long.
    let text_width = inner.saturating_sub(2);
    let text_lines: Vec<String> = view.text.map(|(t, _)| t.lines().flat_map(|line| wrap(line, text_width)).collect()).unwrap_or_default();
    let text_rows = if view.text.is_some() { (text_lines.len().max(1)).min(((size.1 / ch) as usize).saturating_sub(12).max(3)) } else { 0 };
    let mut rows = 2 + body.len() + 1;
    if view.entry.is_some() {
        rows += 2;
    }
    if view.text.is_some() {
        rows += text_rows + 1;
    }
    rows += 1;
    let height = rows as u16;
    let top = (size.1.saturating_sub(u32::from(height) * ch) / 3) as i32;
    let grid = modal_box(c, size, top, cols, height, colors);
    let mut row = 0u16;
    c.text(grid, 1, row, &truncate(view.heading, inner), colors.fg, true);
    row += 2;
    for line in &body {
        c.text(grid, 1, row, line, colors.fg, false);
        row += 1;
    }
    row += 1;
    let max_scroll = text_lines.len().saturating_sub(text_rows);
    if let Some((_, scroll)) = view.text {
        let scroll = scroll.min(max_scroll);
        for r in 0..text_rows as u16 {
            c.fill(grid, 1, row + r, cols - 2, colors.bg);
            if let Some(line) = text_lines.get(scroll + usize::from(r)) {
                c.text(grid, 2, row + r, line, colors.fg, false);
            }
        }
        row += text_rows as u16 + 1;
    }
    if let Some(entry) = view.entry {
        entry_line(c, grid, row, cols, EntryView { entry, placeholder: "", focused: true }, colors);
        row += 2;
    }
    // The buttons, right-aligned, the focused one highlighted.
    let labels: Vec<String> = view.buttons.iter().map(|b| format!(" {} ", b.label)).collect();
    let total: usize = labels.iter().map(|l| width(l) + 1).sum();
    let mut col = cols.saturating_sub(total as u16);
    for (i, (button, label)) in view.buttons.iter().zip(&labels).enumerate() {
        let w = width(label) as u16;
        let fg = match button.tone {
            Tone::Plain => colors.fg,
            Tone::Suggested => colors.accent,
            Tone::Destructive => colors.danger,
        };
        let bg = if i == view.focus { colors.selected } else { colors.bg };
        c.fill(grid, col, row, w, bg);
        c.text(grid, col, row, label, fg, i == view.focus);
        let r = c.cells_rect(grid, col, row, w, 1);
        c.hit(r, Hit::Button(i));
        col += w + 1;
    }
    max_scroll
}

/// A menu item.
pub struct MenuRow {
    pub label: String,
    pub enabled: bool,
    /// A toggle's state.
    pub checked: Option<bool>,
    /// A line above the item, between sections.
    pub separated: bool,
}

/// A menu at (`x`, `y`), kept inside the window.
pub fn menu(c: &mut Canvas, size: (u32, u32), (x, y): (f64, f64), items: &[MenuRow], selected: Option<usize>, colors: &Colors) {
    let (cw, ch) = c.cell;
    let cols = items.iter().map(|i| width(&i.label)).max().unwrap_or(0) as u16 + 5;
    let rows = items.len() as u16;
    let (w, h) = (u32::from(cols) * cw + 2 * (cw / 2), u32::from(rows) * ch + cw);
    let x = (x as i32).min(size.0 as i32 - w as i32).max(0) + (cw / 2) as i32;
    let y = (y as i32).min(size.1 as i32 - h as i32).max(0) + (cw / 2) as i32;
    let grid = c.grid(x, y, cols, rows, cw / 2, colors.panel);
    let rect = c.frame.grids[grid].pane;
    c.border(rect, 1, colors.border);
    c.hit(rect, Hit::Inside);
    for (i, item) in items.iter().enumerate() {
        let row = i as u16;
        if Some(i) == selected && item.enabled {
            c.fill(grid, 0, row, cols, colors.selected);
        }
        if let Some(checked) = item.checked {
            c.text(grid, 1, row, if checked { "\u{2713}" } else { " " }, colors.fg, false);
        }
        let fg = if item.enabled { colors.fg } else { colors.dim };
        c.text(grid, 3, row, &item.label, fg, false);
        let r = c.cells_rect(grid, 0, row, cols, 1);
        if item.separated && i > 0 {
            c.rect(r.0, r.1, r.2, 1, colors.border);
        }
        c.hit(r, Hit::Row(i));
    }
}

/// A one-line label box with `text` at (`x`, `y`), or right-aligned at `x`
/// when `right`; returns its rectangle.
pub fn label(c: &mut Canvas, (x, y): (i32, i32), right: bool, text: &str, fg: Color, bg: Color, border: Option<Color>) -> (i32, i32, u32, u32) {
    let (cw, _) = c.cell;
    let cols = width(text) as u16 + 2;
    let x = if right { x - i32::from(cols) * cw as i32 } else { x };
    let grid = c.grid(x, y, cols, 1, 0, bg);
    c.text(grid, 1, 0, text, fg, false);
    let rect = c.frame.grids[grid].pane;
    if let Some(border) = border {
        c.border(rect, 1, border);
    }
    rect
}

/// A toast at the bottom of the window (libadwaita's).
pub fn toast(c: &mut Canvas, size: (u32, u32), text: &str, colors: &Colors) {
    let (cw, ch) = c.cell;
    let cols = (size.0 / cw).saturating_sub(4) as usize;
    let text = truncate(text, cols.saturating_sub(2));
    let w = (width(&text) as u32 + 2) * cw;
    let x = (size.0.saturating_sub(w) / 2) as i32;
    let y = size.1 as i32 - 3 * ch as i32;
    label(c, (x, y), false, &text, colors.fg, colors.panel, Some(colors.border));
}

/// The search box of a pane: the entry, the match count and the buttons,
/// at the pane's top right.
pub fn search_box(c: &mut Canvas, pane: PaneId, rect: (i32, i32, u32, u32), entry: &LineEdit, count: &str, focused: bool, colors: &Colors) {
    let (cw, ch) = c.cell;
    let entry_cols = 22u16;
    let count_cols = 8u16;
    let cols = entry_cols + count_cols + 8;
    let pad = cw / 2;
    let w = u32::from(cols) * cw + 2 * pad;
    let x = rect.0 + rect.2 as i32 - w as i32 - cw as i32 + pad as i32;
    let y = rect.1 + (ch / 2) as i32 + pad as i32;
    let grid = c.grid(x.max(rect.0 + pad as i32), y, cols, 1, pad, colors.panel);
    let pane_rect = c.frame.grids[grid].pane;
    c.border(pane_rect, 1, if focused { colors.accent } else { colors.border });
    c.hit(pane_rect, Hit::SearchEntry(pane));
    entry_line(c, grid, 0, entry_cols, EntryView { entry, placeholder: "Find\u{2026}", focused }, colors);
    c.hit(c.cells_rect(grid, 0, 0, entry_cols, 1), Hit::SearchEntry(pane));
    let count_text = format!("{count:>width$}", width = usize::from(count_cols));
    c.text(grid, entry_cols + 1, 0, &count_text, colors.dim, false);
    let buttons = [("\u{2191}", Hit::SearchUp(pane)), ("\u{2193}", Hit::SearchDown(pane)), ("\u{d7}", Hit::SearchClose(pane))];
    for (i, (glyph, hit)) in buttons.into_iter().enumerate() {
        let col = entry_cols + count_cols + 2 + 2 * i as u16;
        c.text(grid, col, 0, glyph, colors.fg, false);
        let r = c.cells_rect(grid, col, 0, 2, 1);
        c.hit(r, hit);
    }
}

/// What ghostty draws over a pane, at its rectangle.
pub fn pane_overlays(c: &mut Canvas, pane: PaneId, rect: (i32, i32, u32, u32), o: &Overlays, search: Option<(&LineEdit, &str, bool)>, colors: &Colors) {
    let (x, y, w, h) = rect;
    let (cw, ch) = c.cell;
    if let Some((fill, opacity)) = o.veil {
        let color = Colors::with_alpha([fill[0], fill[1], fill[2], 255], opacity);
        c.under.rects.push(Rect { x, y, w, h, color });
    }
    if let Some(progress) = o.progress {
        let color = if progress.error { colors.danger } else { colors.accent };
        let bar = 3;
        match progress.fraction {
            Some(fraction) => c.rect(x, y, (f64::from(w) * fraction).round() as u32, bar, color),
            None => {
                // GTK's pulse: a fifth of the width going back and forth.
                let t = progress.since.elapsed().as_secs_f64();
                let span = f64::from(w) * 0.8;
                let phase = (t * 0.8).fract();
                let at = if phase < 0.5 { phase * 2.0 } else { 2.0 - phase * 2.0 };
                c.rect(x + (span * at) as i32, y, w / 5, bar, color);
            }
        }
    }
    if o.split {
        // ghostty's drag handle, at the top middle of a split pane.
        let hw = (cw * 3).min(w);
        let hx = x + (w - hw) as i32 / 2;
        c.rect(hx, y + 2, hw, 3, Colors::with_alpha(colors.dim, 0.6));
        c.hit((hx - cw as i32, y, hw + 2 * cw, ch / 2 + 2), Hit::DragHandle(pane));
    }
    if let Some(dir) = o.drop {
        let (dx, dy, dw, dh) = match dir {
            mux::Direction::Left => (x, y, w / 2, h),
            mux::Direction::Right => (x + (w / 2) as i32, y, w - w / 2, h),
            mux::Direction::Up => (x, y, w, h / 2),
            mux::Direction::Down => (x, y + (h / 2) as i32, w, h - h / 2),
        };
        c.rect(dx, dy, dw, dh, Colors::with_alpha(colors.accent, 0.35));
    }
    if let Some((top, total, shown)) = o.scrollbar {
        let track = h.saturating_sub(4);
        let thumb = ((f64::from(track) * shown as f64 / total as f64).round() as u32).max(ch.min(track));
        let at = ((f64::from(track - thumb) * top as f64 / (total - shown) as f64).round()) as i32;
        let sw = (cw / 2).max(4);
        c.rect(x + w as i32 - sw as i32 - 2, y + 2 + at, sw, thumb, Colors::with_alpha(colors.fg, 0.45));
        c.hit((x + w as i32 - cw as i32, y, cw, h), Hit::Scrollbar(pane));
    }
    if let Some((cols, rows)) = o.resize {
        let text = format!("{cols} x {rows}");
        let tw = (width(&text) as u32 + 2) * cw;
        let at = (x + (w.saturating_sub(tw) / 2) as i32, y + (h.saturating_sub(ch) / 2) as i32);
        label(c, at, false, &text, colors.fg, colors.panel, Some(colors.border));
    }
    if let Some(text) = &o.copy_label {
        label(c, (x + w as i32 - cw as i32, y + (ch / 2) as i32), true, text, colors.fg, colors.panel, Some(colors.border));
    }
    if let Some((entry, count, focused)) = search {
        search_box(c, pane, rect, entry, count, focused, colors);
    }
    if let Some((url, left_half)) = &o.url {
        let cols = (w / cw).saturating_sub(2) as usize;
        let text = truncate(url, cols.saturating_sub(2));
        let at_y = y + h as i32 - ch as i32;
        if *left_half {
            label(c, (x + w as i32, at_y), true, &text, colors.fg, colors.panel, None);
        } else {
            label(c, (x, at_y), false, &text, colors.fg, colors.panel, None);
        }
    }
    if let Some(code) = o.exited {
        let (title, tone) = if code == 0 { ("Command Succeeded", colors.success) } else { ("Command Failed", colors.danger) };
        let cols = (w / cw).max(1) as u16;
        let by = y + h as i32 - ch as i32;
        let grid = c.grid(x, by, cols, 1, 0, Colors::with_alpha(tone, 1.0));
        let fg = colors.bg;
        c.text(grid, 1, 0, title, fg, true);
        let close = " Close ";
        let col = cols.saturating_sub(width(close) as u16 + 1);
        c.fill(grid, col, 0, width(close) as u16, colors.bg);
        c.text(grid, col, 0, close, tone, true);
        let r = c.cells_rect(grid, col, 0, width(close) as u16, 1);
        c.hit(r, Hit::BannerClose(pane));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_cut_and_wrapped_by_cells() {
        assert_eq!(truncate("hello", 5), "hello");
        assert_eq!(truncate("hello world", 6), "hello\u{2026}");
        assert_eq!(truncate("\u{65e5}\u{672c}\u{8a9e}", 4), "\u{65e5}\u{2026}");
        assert_eq!(wrap("one two three", 7), ["one two", "three"]);
        assert_eq!(wrap("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(wrap("a\nb", 4), ["a", "b"]);
    }

    #[test]
    fn hits_find_the_widget_on_top() {
        let mut c = Canvas::new((10, 20));
        c.hit((0, 0, 100, 100), Hit::Inside);
        c.hit((10, 10, 10, 10), Hit::Row(3));
        assert_eq!(c.hit_at(15.0, 15.0), Some(Hit::Row(3)));
        assert_eq!(c.hit_at(50.0, 50.0), Some(Hit::Inside));
        assert_eq!(c.hit_at(150.0, 50.0), None);
    }

    // A theme without [ui] and [tab-bar] has the colors mixed from the
    // terminal's as before, and the tabs take the interface's.
    #[test]
    fn unset_interface_colors_are_mixed_from_the_terminals() {
        let config = Config::default();
        let c = Colors::new(&config);
        let (bg, fg) = ([0x28, 0x2c, 0x34, 255], [255; 4]);
        let palette = |i: usize| rgb(config.scheme.palette[i]);
        assert_eq!((c.bg, c.fg, c.bar), (bg, fg, [53, 57, 64, 255]));
        assert_eq!((c.dim, c.panel, c.selected), (mix(bg, fg, 0.55), mix(bg, fg, 0.10), mix(c.panel, fg, 0.18)));
        assert_eq!((c.divider, c.border), (mix(bg, fg, 0.30), mix(bg, fg, 0.30)));
        assert_eq!((c.accent, c.danger, c.success), (palette(4), palette(1), palette(2)));
        assert_eq!((c.tab_bg, c.tab_fg, c.tab_dim), (c.bg, c.fg, c.dim));
        assert_eq!((c.tab_indicator, c.tab_attention), (c.accent, c.danger));
    }

    // A theme's colors win; the tabs follow the interface's colors it sets,
    // and the interface's border the pane dividers' until it sets its own.
    #[test]
    fn a_themes_interface_colors_win() {
        let color = |v: u8| Rgb { r: v, g: v, b: v };
        let mut config = Config::default();
        config.scheme.ui.background = Some(color(1));
        config.scheme.ui.accent = Some(color(2));
        config.scheme.tab_bar.active_foreground = Some(color(3));
        config.scheme.split_divider = Some(color(4));
        let c = Colors::new(&config);
        assert_eq!((c.bg, c.tab_bg), ([1, 1, 1, 255], [1, 1, 1, 255]));
        assert_eq!((c.accent, c.tab_indicator), ([2, 2, 2, 255], [2, 2, 2, 255]));
        assert_eq!((c.fg, c.tab_fg), ([255; 4], [3, 3, 3, 255]));
        assert_eq!((c.divider, c.border), ([4, 4, 4, 255], [4, 4, 4, 255]));
        config.scheme.ui.border = Some(color(5));
        assert_eq!(Colors::new(&config).border, [5, 5, 5, 255]);
    }

    // A row's icon sits at the left of its two lines, centered on them, and
    // every row's text starts after the icons' column.
    #[test]
    fn list_rows_show_their_icons_at_the_left() {
        let mut c = Canvas::new((10, 20));
        let colors = Colors::new(&Config::default());
        assert_eq!(list_icon_size((10, 20)), 30);
        let icon = Arc::new(Pixels::new(30, 30, vec![255; 30 * 30 * 4]));
        let row = |icon| Row { title: "Profile".into(), subtitle: "program".into(), accel: String::new(), emphasized: false, icon };
        let rows = [row(Some(icon.clone())), row(None)];
        let entry = LineEdit::default();
        let view = ListView { entry: &entry, placeholder: "", rows: &rows, selected: Some(0), scroll: 0, icons: true };
        list(&mut c, (1000, 800), &view, &colors);
        let grid = &c.frame.grids[0];
        // Column 1 of the first row's lines (2 and 3), 5 pixels down.
        assert_eq!(c.frame.images, [Image { x: grid.x + 10, y: grid.y + 2 * 20 + 5, pixels: icon }]);
        // The icon takes 3 columns and leaves one blank: the text starts at 5.
        let text = |row: u16| grid.row(row)[5..12].iter().map(|cell| char::from_u32(cell.ch).unwrap_or(' ')).collect::<String>();
        assert_eq!([text(2), text(3), text(4)], ["Profile", "program", "Profile"]);
    }

    #[test]
    fn tabs_share_the_bar_and_mark_the_active_one() {
        let mut c = Canvas::new((10, 20));
        let colors = Colors::new(&Config::default());
        let tabs = [
            TabLabel { title: "one".into(), active: false, attention: false },
            TabLabel { title: "two".into(), active: true, attention: false },
        ];
        let ranges = tab_bar(&mut c, 0, 400, false, &tabs, 0, &colors);
        assert_eq!(ranges, [(0, (0, 200)), (1, (200, 400))]);
        assert_eq!(c.hit_at(50.0, 5.0), Some(Hit::Tab(0)));
        assert_eq!(c.hit_at(385.0, 5.0), Some(Hit::TabClose(1)));
        // Each tab is a grid of its own, over all its pixels.
        let text = |grid: &Grid| -> String {
            grid.row(0).iter().filter(|cell| cell.ch != 0).map(|cell| char::from_u32(cell.ch).unwrap()).collect()
        };
        assert!(text(&c.frame.grids[0]).contains("one") && text(&c.frame.grids[1]).contains("two"));
        assert_eq!((c.frame.grids[0].pane, c.frame.grids[1].pane), ((0, 0, 200, 20), (200, 0, 200, 20)));
        assert_eq!(c.frame.grids[1].bg, colors.tab_bg);
        assert!(c.frame.rects.iter().any(|r| r.color == colors.tab_indicator && r.x == 200));
    }

    // The line between two tabs is where a split's divider is: at the
    // middle pixel of the bar's width less the divider's, rounded, as
    // window.rs's place puts the divider of two halves; in the theme's color.
    #[test]
    fn the_line_between_two_tabs_is_where_a_splits_divider_is() {
        let mut config = Config::default();
        config.scheme.tab_bar.separator = Some(Rgb { r: 1, g: 2, b: 3 });
        let colors = Colors::new(&config);
        assert_eq!(colors.tab_separator, [1, 2, 3, 255]);
        let tab = |active| TabLabel { title: "t".into(), active, attention: false };
        for (width, middle) in [(1279, 639), (1280, 640), (1281, 640), (1283, 641)] {
            let mut c = Canvas::new((9, 20));
            tab_bar(&mut c, 0, width, false, &[tab(true), tab(false)], 0, &colors);
            let lines: Vec<i32> = c.frame.rects.iter().filter(|r| r.color == colors.tab_separator).map(|r| r.x).collect();
            assert_eq!(lines, [middle], "{width} pixels wide");
            // place's divider of a split at 0.5 across `width` pixels.
            assert_eq!((f64::from(width - 1) * 0.5).round() as i32, middle);
        }
    }

    // A bar at the bottom is where it is put, with the selected tab's line
    // on its top edge, next to the terminal.
    #[test]
    fn a_bar_at_the_bottom_marks_its_top_edge() {
        let mut c = Canvas::new((10, 20));
        let colors = Colors::new(&Config::default());
        let tabs = [TabLabel { title: "one".into(), active: true, attention: false }];
        tab_bar(&mut c, 100, 400, true, &tabs, 0, &colors);
        assert_eq!(c.hit_at(50.0, 105.0), Some(Hit::Tab(0)));
        assert_eq!(c.hit_at(50.0, 5.0), None);
        let line = c.frame.rects.iter().find(|r| r.color == colors.tab_indicator).expect("the selected tab's line");
        assert_eq!((line.y, line.h), (100, 2));
    }

    // As GTK's tab bar with expanded tabs, the tabs take the whole bar
    // however few they are, to its last pixel, whatever the cells.
    #[test]
    fn tabs_fill_the_bar_to_its_last_pixel() {
        let colors = Colors::new(&Config::default());
        let tab = |active| TabLabel { title: "t".into(), active, attention: false };
        let mut c = Canvas::new((10, 20));
        assert_eq!(tab_bar(&mut c, 0, 2005, false, &[tab(true)], 0, &colors), [(0, (0, 2005))]);
        let mut c = Canvas::new((10, 20));
        let ranges = tab_bar(&mut c, 0, 405, false, &[tab(false), tab(false), tab(true)], 0, &colors);
        assert_eq!(ranges, [(0, (0, 135)), (1, (135, 269)), (2, (269, 405))]);
        assert_eq!(c.hit_at(404.0, 5.0), Some(Hit::TabClose(2)));
        assert!(c.frame.rects.iter().any(|r| r.color == colors.tab_indicator && (r.x, r.w) == (269, 136)));
        assert_eq!(c.frame.grids[2].pane, (269, 0, 136, 20));
    }

    #[test]
    fn tabs_that_do_not_fit_scroll() {
        // 40 cells hold 6 tabs of 6 cells or more; the bar shows them from
        // the first.
        assert_eq!(tab_slots(40, 10), 6);
        assert_eq!(tab_slots(40, 2), 2);
        let mut c = Canvas::new((10, 20));
        let colors = Colors::new(&Config::default());
        let tabs: Vec<TabLabel> =
            (0..10).map(|i| TabLabel { title: format!("t{i}"), active: i == 7, attention: false }).collect();
        let ranges = tab_bar(&mut c, 0, 400, false, &tabs, 4, &colors);
        assert_eq!(ranges.iter().map(|(i, _)| *i).collect::<Vec<_>>(), [4, 5, 6, 7, 8, 9]);
        assert_eq!(ranges[0].1, (0, 67));
        assert_eq!(c.hit_at(70.0, 5.0), Some(Hit::Tab(5)));
    }

    /// The interface's text reaches the screen through the renderer.
    #[test]
    fn tab_titles_are_drawn() {
        let gpu = render::Gpu::new(None).expect("a GPU");
        let fonts = font::Fonts::new(font::DEFAULT_FAMILY, 12.0, 1.0).expect("the bundled font");
        let mut renderer = render::Renderer::new(&gpu, wgpu::TextureFormat::Rgba8Unorm, fonts.clone());
        let mut c = Canvas::new((fonts.cell_width, fonts.cell_height));
        let colors = Colors::new(&Config::default());
        let tabs = [TabLabel { title: "MMMM".into(), active: true, attention: false }];
        tab_bar(&mut c, 0, 400, false, &tabs, 0, &colors);
        let mut target = render::Target::offscreen(&gpu, 400, 40);
        renderer.draw(&gpu, &mut target, &mut c.frame, (0, 0, 400, 40), true);
        let pixels = target.pixels(&gpu);
        let bright = pixels.chunks(4).filter(|p| p[0] > 200 && p[1] > 200 && p[2] > 200).count();
        assert!(bright > 20, "{bright} bright pixels");
    }
}
