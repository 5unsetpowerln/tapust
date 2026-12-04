//! A pane (ghostty's surface): the terminal in its rectangle of the window,
//! with what ghostty shows over it: the progress bar, the child exited
//! banner, the resize overlay, the hovered link, the search box, the
//! unfocused-split veil, the drag handle, the drop target and the
//! scrollbar, which the window draws from `overlays`. The window gives the
//! pane its pointer, wheel, key and input method events in device pixels
//! relative to the pane. In tmux's copy mode the pane shows the mode's
//! frozen copy of its screen, and the mouse selects on that copy.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use font::Fonts;
use mux::{CopyCommand, CopyResult, Direction, ModeKeys, PaneId, PaneSearch};
use render::frame::{Frame, Grid};
use render::{Gpu, Renderer, Target};
use term::{Point, Selection};

use crate::bindings::{self, FontSize, Scroll};
use crate::clipboard::{self, Selection as Clip};
use crate::compose;
use crate::config::{Config, CopyOnSelect, PaddingBalance};
use crate::copy::CopyMode;
use crate::edit::LineEdit;
use crate::links;
use crate::mainloop::{self, Source};
use crate::mouse;
use crate::notifications::DesktopNotifications;
use crate::pty::Shared;
use crate::search;
use crate::selection::{self, DragPoint};
use crate::theme;

/// What a surface tells the application.
pub enum Event {
    /// The pane's rectangle holds a new grid.
    Resized { pane: PaneId, cols: u16, rows: u16, cell: (u32, u32) },
    /// A click asks for the pane to be the active one.
    Focused { pane: PaneId },
    /// The bell-ringing state changed (the tab title shows it).
    BellChanged,
    /// The middle button asks to paste the primary selection.
    PastePrimary,
    /// The surface's selection appeared or went away (the Copy action).
    SelectionChanged,
    /// copy-on-select put the selection on the clipboard.
    SelectionCopied,
    /// A touchpad swipe asks for the next (or previous) tab.
    SwipeTab { next: bool },
    /// A right click not reported to the program opens the context menu at
    /// (`x`, `y`) in the pane.
    ContextMenu { pane: PaneId, x: f64, y: f64 },
    /// The cell size in device pixels is known or changed (ghostty's
    /// cell_size action), with the scale and the padding around the grid
    /// (horizontal, vertical) in device pixels.
    CellSize { cell: (u32, u32), scale: f64, padding: (u32, u32) },
    /// The child exited banner's Close button: close without confirmation.
    ChildExitedClose { pane: PaneId },
    /// The wheel in copy mode, `lines` lines up or down: tmux's wheel in
    /// copy mode scrolls the view.
    CopyWheel { pane: PaneId, up: bool, lines: u32 },
}

pub type Handler = Rc<dyn Fn(Event) -> bool>;

/// A mouse button as the pane takes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Middle,
    Right,
}

impl Button {
    fn number(self) -> u32 {
        match self {
            Button::Left => 1,
            Button::Middle => 2,
            Button::Right => 3,
        }
    }

    fn mouse(self) -> mouse::Button {
        match self {
            Button::Left => mouse::Button::Left,
            Button::Middle => mouse::Button::Middle,
            Button::Right => mouse::Button::Right,
        }
    }
}

/// ghostty's SelectionGesture for the left button.
#[derive(Default)]
struct Gesture {
    /// Clicks in the current series (1 cell, 2 word, 3 line or output).
    count: u8,
    /// The third click held ctrl: it and its drag select whole outputs
    /// (ghostty's left_click_behavior .output).
    output: bool,
    last_press: Option<Instant>,
    /// Where the series started, in device pixels.
    first_px: (f64, f64),
    click: Option<DragPoint>,
    left_down: bool,
    /// The press became a selection drag (ghostty's left_click_dragged).
    dragged: bool,
}

/// The drawing state.
struct Draw {
    renderer: Option<Renderer>,
    frame: Frame,
    shared: Option<Arc<Shared<term::Terminal>>>,
    term_bg: [u8; 4],
    /// Draw every row on the next frame.
    full: bool,
    blink_on: bool,
}

/// ghostty's progress bar (OSC 9;4).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Progress {
    /// The share done; none pulses.
    pub fraction: Option<f64>,
    pub error: bool,
    /// When the bar began to pulse, for its animation.
    pub since: Instant,
}

/// The search box at the pane's top right.
#[derive(Default)]
pub struct SearchBox {
    pub open: bool,
    pub entry: LineEdit,
    /// "3/10", or nothing.
    pub count: String,
}

/// What the window draws over the pane, from the pane's state.
pub struct Overlays {
    /// The unfocused-split veil: its fill and opacity.
    pub veil: Option<([u8; 3], f64)>,
    pub progress: Option<Progress>,
    /// The child exited banner, with the exit code.
    pub exited: Option<u32>,
    /// The grid's size, while the resize overlay shows.
    pub resize: Option<(u16, u16)>,
    /// The hovered link's target, and whether the pointer is in the pane's
    /// left half (the label then goes to the right, out of its way).
    pub url: Option<(String, bool)>,
    /// tmux's copy-mode position or a prompt answered by keys.
    pub copy_label: Option<String>,
    pub search: bool,
    /// The scrollbar: the top row shown, the rows there are and the rows
    /// shown, while it is visible.
    pub scrollbar: Option<(usize, usize, usize)>,
    pub drop: Option<Direction>,
    /// The pane is in a split: it has a drag handle.
    pub split: bool,
}

pub struct Surface {
    pub pane: PaneId,
    /// ghostty's surface id, the target of a notification's default action.
    pub id: u64,
    /// The pane's rectangle in the window, in device pixels.
    rect: Cell<(i32, i32, u32, u32)>,
    drop: Cell<Option<Direction>>,
    /// The grid's size shows until then (ghostty's ResizeOverlay).
    resize_until: Cell<Option<Instant>>,
    resize_hide: RefCell<Option<Source>>,
    resize_idle: Cell<bool>,
    pub search: RefCell<SearchBox>,
    found: RefCell<search::Found>,
    /// tmux's copy mode, drawn instead of the terminal while the pane is in it.
    copy: RefCell<Option<CopyMode>>,
    /// The prompt answered by keys that is open, shown instead of the
    /// copy mode's position.
    copy_prompt: RefCell<Option<String>>,
    progress: Cell<Option<Progress>>,
    progress_timer: RefCell<Option<Source>>,
    /// ghostty's SurfaceChildExited: the exit code once the child exited.
    exited: Cell<Option<u32>>,
    notifications: Rc<DesktopNotifications>,
    /// When the running command started (OSC 133;C), ghostty's command_timer.
    command_timer: Cell<Option<Instant>>,
    /// ghostty's surface.notify-on-next-command-finish.
    notify_next_command: Cell<bool>,
    blink_timer: RefCell<Option<Source>>,
    /// The PTY looks like a password prompt (ghostty's password_input).
    password: Cell<bool>,
    /// ghostty's bell-ringing: set by BEL while unfocused, cleared by focus,
    /// a key or a click.
    bell: Cell<bool>,
    /// The input method's preedit string, drawn at the cursor.
    preedit: RefCell<Option<String>>,
    /// The pointer over the pane, in device pixels from its top left.
    pointer: Cell<(f64, f64)>,
    /// The scrollbar shows until then, after the view moved or the pointer
    /// moved over the pane.
    scrollbar_until: Cell<Option<Instant>>,
    /// The pointer is over the scrollbar, which stays while it is.
    scrollbar_over: Cell<bool>,
    /// Wheel movement not yet worth a row (ghostty's pending_scroll_y).
    pending_scroll: Cell<f64>,
    /// Horizontal touchpad movement toward a tab switch, and the timer that
    /// forgets it.
    pending_swipe: Cell<f64>,
    swipe_reset: RefCell<Option<Source>>,
    gesture: RefCell<Gesture>,
    /// Mouse buttons held (bit per button number), for motion reports.
    buttons: Cell<u8>,
    /// A left click that only focused the surface; its release is ignored.
    suppress_left_release: Cell<bool>,
    /// Scrolls while a selection is dragged above or below the surface.
    autoscroll: RefCell<Option<(Source, bool)>>,
    /// Modifiers held, for the pointer's shape.
    mods: Cell<mouse::Mods>,
    /// The CSS name of the pointer's shape over the pane.
    cursor: Cell<&'static str>,
    /// The link under the pointer while ctrl is held.
    hover: RefCell<Option<links::Link>>,
    last_blink_reset: Cell<Option<Instant>>,
    /// The pane's font size (ghostty's font_size), which its fonts are
    /// loaded at, multiplied by `font_scale`.
    font_points: Cell<f32>,
    /// What reset_font_size goes back to (ghostty's original_font_size):
    /// the size the pane was made with, the configured one after a reload.
    font_base: Cell<f32>,
    /// The size was changed with a binding (ghostty's font_size_adjusted),
    /// so a reload leaves it.
    font_adjusted: Cell<bool>,
    font_scale: Cell<f64>,
    fonts: RefCell<Option<Fonts>>,
    /// A timer draws again when a synchronized update times out.
    sync_timer: Rc<Cell<bool>>,
    config: RefCell<Rc<Config>>,
    cell_idle: Cell<bool>,
    handler: Handler,
    draw: RefCell<Draw>,
    created: Instant,
    pub focused: Cell<bool>,
    split: Cell<bool>,
    size: Cell<(u16, u16)>,
    /// The padding around the grid, from the last size.
    pad: Cell<Padding>,
    /// The surface has something new to draw.
    needs_draw: Rc<Cell<bool>>,
    /// Frames drawn so far.
    #[cfg(test)]
    pub renders: Cell<u32>,
}

/// Zig's std.fs.path.resolve for an absolute `dir`: `path` joined to it
/// with `.` and `..` segments and repeated slashes folded away.
fn resolve_path(dir: &str, path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in dir.split('/').chain(path.split('/')) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    format!("/{}", parts.join("/"))
}

impl Drop for Surface {
    fn drop(&mut self) {
        self.notifications.clear();
    }
}

/// ghostty's surface id: random and never 0. The standard library's hash
/// keys are random per process and differ per RandomState.
fn surface_id() -> u64 {
    use std::hash::{BuildHasher, RandomState};
    loop {
        let id = RandomState::new().hash_one(0u8);
        if id != 0 {
            return id;
        }
    }
}

/// ghostty's internal_os.open: a path or URL in the desktop's application
/// for it.
pub fn open_default(url: impl AsRef<std::ffi::OsStr>) {
    let url = url.as_ref();
    if let Err(err) = open::that_detached(url) {
        eprintln!("tapust: cannot open {}: {err}", url.to_string_lossy());
    }
}

/// The grid a size holds before the surface is drawn, its fonts' cell size
/// and the padding across and down, in device pixels (as Event::CellSize).
pub struct Estimate {
    pub grid: (u16, u16),
    pub cell: (u32, u32),
    pub padding: (u32, u32),
}

/// ghostty's sync_reset_ms: a synchronized update ends a second after it began.
const SYNC_TIMEOUT: Duration = Duration::from_secs(1);

/// How long the scrollbar shows after it appeared (GTK's overlay scrollbar's
/// INDICATOR_FADE_OUT_DELAY).
const SCROLLBAR_SHOWN: Duration = Duration::from_millis(2000);

fn load_fonts(family: &str, points: f32, scale: f64) -> Option<Fonts> {
    Fonts::new(family, points, scale).inspect_err(|err| eprintln!("tapust: cannot load fonts: {err}")).ok()
}

/// The configured background, which the padding and the window show.
pub fn background(config: &Config) -> [u8; 4] {
    let palette = config.term_palette();
    compose::resolve(term::Color::Default, &palette, palette.background)
}

pub fn opacity(config: &Config) -> u8 {
    (config.background_opacity * 255.0).round() as u8
}

/// The space around the grid in device pixels (ghostty's renderer Padding).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Padding {
    top: u32,
    bottom: u32,
    left: u32,
    right: u32,
}

/// ghostty's scaledPadding: window-padding-x and -y from points at 96 dpi,
/// floored.
fn explicit_padding(config: &Config, scale: f64) -> Padding {
    let px = |points: u32| (f64::from(points) * 96.0 / 72.0 * scale).floor() as u32;
    let ((left, right), (top, bottom)) = (config.window_padding_x, config.window_padding_y);
    Padding { top: px(top), bottom: px(bottom), left: px(left), right: px(right) }
}

/// The grid `width` x `height` device pixels hold inside the padding `pad`,
/// and the padding then: ghostty's balancePadding splits what the grid
/// leaves evenly around it, with `true` moving what the top gets beyond the
/// side padding and half a cell to the bottom.
fn layout(width: u32, height: u32, (cw, ch): (u32, u32), pad: Padding, balance: PaddingBalance) -> ((u16, u16), Padding) {
    let fit = |size: u32, start: u32, end: u32, cell: u32| (size.saturating_sub(start + end) / cell.max(1)).max(1);
    let (cols, rows) = (fit(width, pad.left, pad.right, cw), fit(height, pad.top, pad.bottom, ch));
    let grid = (cols as u16, rows as u16);
    if balance == PaddingBalance::False {
        return (grid, pad);
    }
    let (x, y) = (width.saturating_sub(cols * cw) / 2, height.saturating_sub(rows * ch) / 2);
    let mut balanced = Padding { top: y, bottom: y, left: x, right: x };
    if balance == PaddingBalance::True {
        let shift = balanced.top.saturating_sub((pad.left + pad.right + cw) / 2);
        balanced.top -= shift;
        balanced.bottom += shift;
    }
    (grid, balanced)
}

/// ghostty's calcDropDirection: the side nearest to (`x`, `y`), compared
/// left, right, top, bottom.
pub fn drop_direction(x: f64, y: f64, w: f64, h: f64) -> Direction {
    let (l, t) = (x / w, y / h);
    let (r, b) = (1.0 - l, 1.0 - t);
    let min = l.min(t).min(r).min(b);
    if min == l {
        Direction::Left
    } else if min == r {
        Direction::Right
    } else if min == t {
        Direction::Up
    } else {
        Direction::Down
    }
}

impl Surface {
    /// A pane's surface with its fonts at `font_points`, which reset_font_size
    /// goes back to, at the window's `scale`.
    pub fn new(pane: PaneId, config: Rc<Config>, font_points: f32, scale: f64, handler: Handler) -> Rc<Surface> {
        let (term_bg, opacity) = (background(&config), opacity(&config));
        let id = surface_id();
        let fonts = load_fonts(config.font_family(), font_points, scale);
        let surface = Rc::new(Surface {
            pane,
            id,
            rect: Cell::new((0, 0, 0, 0)),
            drop: Cell::new(None),
            resize_until: Cell::new(None),
            resize_hide: RefCell::new(None),
            resize_idle: Cell::new(false),
            search: RefCell::new(SearchBox::default()),
            found: RefCell::new(search::Found::default()),
            copy: RefCell::new(None),
            copy_prompt: RefCell::new(None),
            progress: Cell::new(None),
            progress_timer: RefCell::new(None),
            exited: Cell::new(None),
            notifications: DesktopNotifications::new(id),
            command_timer: Cell::new(None),
            notify_next_command: Cell::new(false),
            blink_timer: RefCell::new(None),
            password: Cell::new(false),
            bell: Cell::new(false),
            preedit: RefCell::new(None),
            pointer: Cell::new((0.0, 0.0)),
            scrollbar_until: Cell::new(None),
            scrollbar_over: Cell::new(false),
            pending_scroll: Cell::new(0.0),
            pending_swipe: Cell::new(0.0),
            swipe_reset: RefCell::new(None),
            gesture: RefCell::new(Gesture::default()),
            buttons: Cell::new(0),
            suppress_left_release: Cell::new(false),
            autoscroll: RefCell::new(None),
            mods: Cell::new(mouse::Mods::default()),
            cursor: Cell::new("text"),
            hover: RefCell::new(None),
            last_blink_reset: Cell::new(None),
            font_points: Cell::new(font_points),
            font_base: Cell::new(font_points),
            font_adjusted: Cell::new(false),
            font_scale: Cell::new(scale),
            fonts: RefCell::new(fonts),
            sync_timer: Rc::new(Cell::new(false)),
            config: RefCell::new(config),
            cell_idle: Cell::new(false),
            handler,
            draw: RefCell::new(Draw {
                renderer: None,
                frame: Frame::new(term_bg, opacity),
                shared: None,
                term_bg,
                full: true,
                blink_on: true,
            }),
            created: Instant::now(),
            focused: Cell::new(false),
            split: Cell::new(false),
            size: Cell::new((0, 0)),
            pad: Cell::new(Padding::default()),
            needs_draw: Rc::new(Cell::new(true)),
            #[cfg(test)]
            renders: Cell::new(0),
        });
        surface.schedule_cell_size();
        surface
    }

    /// Asks the window to draw the pane again.
    pub fn queue_render(&self) {
        self.needs_draw.set(true);
    }

    /// Whether the pane has something new to draw; the window draws it then.
    pub fn take_needs_draw(&self) -> bool {
        self.needs_draw.replace(false)
    }

    pub fn rect(&self) -> (i32, i32, u32, u32) {
        self.rect.get()
    }

    /// ghostty's setDropOverlayDirection: the side a dragged pane would go.
    pub fn set_drop(&self, dir: Option<Direction>) {
        if self.drop.replace(dir) != dir {
            self.queue_render();
        }
    }

    /// The side of the pane nearest to (`x`, `y`) in the pane.
    pub fn direction(&self, x: f64, y: f64) -> Direction {
        let (_, _, w, h) = self.rect.get();
        drop_direction(x, y, f64::from(w.max(1)), f64::from(h.max(1)))
    }

    /// ghostty's Surface.syncSplitMinSize and cell_size: the window learns
    /// the cell size once the event at hand is handled.
    fn schedule_cell_size(self: &Rc<Self>) {
        if self.cell_idle.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        mainloop::idle_once(move || {
            let Some(s) = weak.upgrade() else { return };
            s.cell_idle.set(false);
            let Some(cell) = s.cell_size() else { return };
            let scale = s.font_scale.get();
            let pad = explicit_padding(&s.config.borrow(), scale);
            let padding = (pad.left + pad.right, pad.top + pad.bottom);
            (s.handler)(Event::CellSize { cell, scale, padding });
        });
    }

    /// The smallest pane in device pixels: one cell and the padding.
    pub fn min_size(&self) -> (u32, u32) {
        let (cw, ch) = self.cell_size().unwrap_or((1, 1));
        let pad = explicit_padding(&self.config.borrow(), self.font_scale.get());
        (cw + pad.left + pad.right, ch + pad.top + pad.bottom)
    }

    /// The window put the pane at `rect` with the window's `scale`: the grid
    /// that fits it with the cell size of its fonts, told to the application.
    pub fn place(self: &Rc<Self>, rect: (i32, i32, u32, u32), scale: f64) {
        let moved = self.rect.replace(rect);
        let scaled = scale != self.font_scale.get();
        if scaled {
            // ghostty's content scale callback: a new scale needs fonts
            // rasterized for it.
            if let Some(fonts) = load_fonts(self.config.borrow().font_family(), self.font_points.get(), scale) {
                self.set_loaded_fonts(fonts);
            }
            self.font_scale.set(scale);
            self.schedule_cell_size();
        }
        if scaled || (moved.2, moved.3) != (rect.2, rect.3) {
            self.resized(rect.2, rect.3);
        } else if moved != rect {
            self.queue_render();
        }
    }

    /// The grid that fits `width` x `height` device pixels with the cell
    /// size of the fonts, told to the application.
    fn resized(self: &Rc<Self>, width: u32, height: u32) {
        let Some((cw, ch)) = self.cell_size() else { return };
        let (cols, rows) = {
            let mut d = self.draw.borrow_mut();
            let config = self.config.borrow();
            let pad = explicit_padding(&config, self.font_scale.get());
            let ((cols, rows), pad) = layout(width, height, (cw, ch), pad, config.window_padding_balance);
            self.pad.set(pad);
            let bg = d.term_bg;
            let origin = (pad.left as i32, pad.top as i32);
            d.frame.grids = vec![Grid::new(self.pane, (0, 0, width, height), origin, (cols, rows), bg)];
            d.full = true;
            (cols, rows)
        };
        // ghostty shows the overlay whenever the grid changes, except for
        // the first size.
        let old = self.size.replace((cols, rows));
        if old != (cols, rows) && old != (0, 0) && self.created.elapsed() >= theme::RESIZE_OVERLAY_DELAY {
            self.schedule_resize_overlay();
        }
        self.queue_render();
        (self.handler)(Event::Resized { pane: self.pane, cols, rows, cell: (cw, ch) });
        self.refresh_search();
    }

    pub fn font_points(&self) -> f32 {
        self.font_points.get()
    }

    /// ghostty's increase_font_size, decrease_font_size and reset_font_size.
    pub fn change_font_size(self: &Rc<Self>, change: FontSize) {
        let points = bindings::font_points(self.font_points.get(), change, self.font_base.get());
        self.font_adjusted.set(change != FontSize::Reset);
        if points != self.font_points.get() {
            self.set_fonts(points);
        }
    }

    /// ghostty's Surface.updateConfig: the new colors, cursor, fonts and
    /// copy-on-select. A size changed with a binding stays, others take the
    /// configured size, which reset_font_size goes back to from now on.
    pub fn apply_config(self: &Rc<Self>, config: Rc<Config>) {
        let family_changed = config.font_family() != self.config.borrow().font_family();
        let palette = config.term_palette();
        if let Some(shared) = self.draw.borrow().shared.clone() {
            let mut term = shared.term.lock();
            term.change_default_palette(palette.clone());
            term.set_default_cursor(config.cursor_style, config.cursor_style_blink);
        }
        if let Some(mode) = self.copy.borrow_mut().as_mut() {
            mode.term_mut().change_default_palette(palette);
        }
        let bg = background(&config);
        {
            let mut d = self.draw.borrow_mut();
            d.term_bg = bg;
            d.frame.window_bg = bg;
            d.frame.opacity = opacity(&config);
            for grid in &mut d.frame.grids {
                grid.bg = bg;
            }
            d.full = true;
        }
        self.font_base.set(config.font_size);
        *self.config.borrow_mut() = config;
        let points = if self.font_adjusted.get() { self.font_points.get() } else { self.font_base.get() };
        if family_changed || points != self.font_points.get() {
            self.set_fonts(points);
        } else {
            // The padding may have changed: the grid is laid out again.
            self.schedule_cell_size();
            let (_, _, width, height) = self.rect.get();
            self.resized(width, height);
        }
        self.queue_render();
    }

    fn set_loaded_fonts(&self, fonts: Fonts) {
        if let Some(renderer) = self.draw.borrow_mut().renderer.as_mut() {
            renderer.set_fonts(fonts.clone());
        }
        *self.fonts.borrow_mut() = Some(fonts);
    }

    /// ghostty's setFontSize: the fonts at `points`, and the grid that fits
    /// the same pixels with their cell size; the split keeps its size.
    fn set_fonts(self: &Rc<Self>, points: f32) {
        let Some(fonts) = load_fonts(self.config.borrow().font_family(), points, self.font_scale.get()) else { return };
        self.set_loaded_fonts(fonts);
        self.font_points.set(points);
        self.schedule_cell_size();
        let (_, _, width, height) = self.rect.get();
        self.resized(width, height);
        self.sync_scrollbar();
    }

    /// ghostty's ResizeOverlay.schedule: the label shows the latest grid
    /// size once the event at hand is handled, for 750 ms.
    fn schedule_resize_overlay(self: &Rc<Self>) {
        if self.resize_idle.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        mainloop::idle_once(move || {
            let Some(s) = weak.upgrade() else { return };
            s.resize_idle.set(false);
            if let Some(old) = s.resize_hide.take() {
                old.remove();
            }
            s.resize_until.set(Some(Instant::now() + theme::RESIZE_OVERLAY));
            s.queue_render();
            let weak = Rc::downgrade(&s);
            let id = mainloop::timeout_once(theme::RESIZE_OVERLAY, move || {
                if let Some(s) = weak.upgrade() {
                    s.resize_hide.take();
                    s.resize_until.set(None);
                    s.queue_render();
                }
            });
            *s.resize_hide.borrow_mut() = Some(id);
        });
    }

    /// The window gives the pane the keyboard focus, or takes it.
    pub fn set_focused(self: &Rc<Self>, focused: bool) {
        if self.focused.replace(focused) == focused {
            return;
        }
        // ghostty's focusGained: DEC 1004 reports focus changes.
        if let Some(shared) = self.draw.borrow().shared.clone() {
            let mut term = shared.term.lock();
            term.set_focused(focused);
            let report = term.modes().focus_events;
            drop(term);
            if report {
                shared.write(if focused { b"\x1b[I" } else { b"\x1b[O" });
            }
        }
        if focused {
            // ghostty's updateFocus: focus clears the bell and the notifications.
            self.set_bell_ringing(false);
            self.notifications.clear();
            // Focus shows the cursor and starts blinking unless it already does.
            if self.blink_timer.borrow().is_none() {
                self.start_blink();
            }
        } else if let Some(timer) = self.blink_timer.take() {
            timer.remove();
        }
        self.queue_render();
    }

    /// The window is split (ghostty's `is-split`): the veil may show and the
    /// drag handle is there.
    pub fn set_split(&self, split: bool) {
        if self.split.replace(split) != split {
            self.queue_render();
        }
    }

    pub fn attach(&self, shared: Arc<Shared<term::Terminal>>) {
        let mut d = self.draw.borrow_mut();
        d.shared = Some(shared);
        d.full = true;
        drop(d);
        self.queue_render();
    }

    /// ghostty's renderer cursor timer: the blink phase flips every 600ms
    /// while the surface has focus.
    fn start_blink(self: &Rc<Self>) {
        if let Some(old) = self.blink_timer.take() {
            old.remove();
        }
        self.draw.borrow_mut().blink_on = true;
        self.queue_render();
        let weak = Rc::downgrade(self);
        let id = mainloop::timeout(theme::BLINK, move || {
            let Some(s) = weak.upgrade() else { return false };
            let mut d = s.draw.borrow_mut();
            d.blink_on = !d.blink_on;
            drop(d);
            s.queue_render();
            true
        });
        *self.blink_timer.borrow_mut() = Some(id);
    }

    /// ghostty's reset_cursor_blink on PTY output, at most every 500ms: the
    /// cursor shows again and the blink timer starts over.
    pub fn output(self: &Rc<Self>) {
        let now = Instant::now();
        if self.last_blink_reset.get().is_some_and(|last| now - last <= theme::BLINK_RESET) {
            return;
        }
        self.last_blink_reset.set(Some(now));
        if self.blink_timer.borrow().is_some() {
            self.start_blink();
        } else {
            self.draw.borrow_mut().blink_on = true;
        }
    }

    /// Runs `f` on the terminal on screen: the copy mode's frozen copy while
    /// the pane is in copy mode, else the live terminal.
    fn shown<R>(&self, f: impl FnOnce(&mut term::Terminal) -> R) -> Option<R> {
        if let Some(mode) = self.copy.borrow_mut().as_mut() {
            return Some(f(mode.term_mut()));
        }
        let shared = self.draw.borrow().shared.clone()?;
        let mut term = shared.term.lock();
        Some(f(&mut term))
    }

    pub fn in_copy_mode(&self) -> bool {
        self.copy.borrow().is_some()
    }

    /// tmux's mode-keys changed: copy mode goes on with the new keys.
    pub fn set_mode_keys(&self, keys: ModeKeys) {
        if let Some(mode) = self.copy.borrow_mut().as_mut() {
            mode.set_keys(keys);
        }
    }

    /// tmux's copy-mode (window_copy_init): a frozen copy of the screen,
    /// with the pane's last search. False while the pane has no terminal.
    pub fn enter_copy_mode(self: &Rc<Self>, keys: ModeKeys, search: Option<PaneSearch>) -> bool {
        let Some(shared) = self.draw.borrow().shared.clone() else { return false };
        let snapshot = shared.term.lock().snapshot();
        *self.copy.borrow_mut() = Some(CopyMode::new(snapshot, keys, search));
        self.copy_changed();
        true
    }

    /// Carries out a copy-mode command (`send -X`), which may end the mode;
    /// `None` when the pane is not in copy mode.
    pub fn copy_command(self: &Rc<Self>, command: &CopyCommand, count: u32) -> Option<CopyResult> {
        let shared = self.draw.borrow().shared.clone()?;
        let result = {
            let mut copy = self.copy.borrow_mut();
            let result = copy.as_mut()?.command(command, count, || shared.term.lock().snapshot());
            if result.cancel {
                *copy = None;
            }
            result
        };
        self.copy_changed();
        Some(result)
    }

    /// window_copy_resize, when the pane is in copy mode.
    pub fn resize_copy_mode(self: &Rc<Self>, cols: u16, rows: u16) {
        let resized = self.copy.borrow_mut().as_mut().map(|mode| mode.resize(cols, rows)).is_some();
        if resized {
            self.copy_changed();
        }
    }

    /// Shows a prompt answered by keys (`(jump forward)`, `(repeat) 3`) in
    /// the copy-mode label while it is open.
    pub fn set_copy_prompt(self: &Rc<Self>, prompt: Option<String>) {
        if *self.copy_prompt.borrow() != prompt {
            *self.copy_prompt.borrow_mut() = prompt;
            self.copy_changed();
        }
    }

    /// The copy mode changed: the label and the pane are drawn again, the
    /// cursor blink starts over as for the output tmux would draw, and the
    /// Copy action follows the selection.
    fn copy_changed(self: &Rc<Self>) {
        self.draw.borrow_mut().full = true;
        self.output();
        self.queue_render();
        (self.handler)(Event::SelectionChanged);
    }

    /// Sets the selection of the terminal on screen for the user;
    /// SelectionChanged tells the application when one appeared or went away.
    fn set_selection(&self, selection: Option<Selection>) {
        let Some(old) = self.shown(|term| {
            let old = term.selection();
            term.set_selection(selection);
            old
        }) else {
            return;
        };
        if old == selection {
            return;
        }
        self.queue_render();
        if old.is_some() != selection.is_some() {
            (self.handler)(Event::SelectionChanged);
        }
    }

    pub fn clear_selection(&self) {
        self.set_selection(None);
    }

    pub fn has_selection(&self) -> bool {
        self.shown(|term| term.selection().is_some()) == Some(true)
    }

    /// Puts the selection on `to` as ghostty's copy_to_clipboard = .mixed
    /// does, as plain text and HTML. False when there is no text selected.
    pub fn copy_selection(&self, to: Clip) -> bool {
        let copy = |term: &mut term::Terminal| {
            term.selection().map(|s| (selection::text(term, &s), selection::html(term, &s)))
        };
        let Some((text, html)) = self.shown(copy).flatten() else { return false };
        if text.is_empty() {
            return false;
        }
        clipboard::store(to, &text, Some(&html));
        true
    }

    /// ghostty's select_all, copied like a selection made with the mouse.
    pub fn select_all(&self) {
        let all = self.shown(|term| selection::all(term)).flatten();
        if all.is_some() {
            self.set_selection(all);
            self.copy_on_select();
        }
    }

    /// ghostty's copy-on-select, which copies as .mixed too; the clipboard
    /// gets ghostty's toast.
    fn copy_on_select(&self) {
        let mode = self.config.borrow().copy_on_select;
        if matches!(mode, CopyOnSelect::Primary | CopyOnSelect::Both) {
            self.copy_selection(Clip::Primary);
        }
        if matches!(mode, CopyOnSelect::Clipboard | CopyOnSelect::Both) && self.copy_selection(Clip::Clipboard) {
            (self.handler)(Event::SelectionCopied);
        }
    }

    /// The cell under (`x`, `y`) device pixels from the pane's top left,
    /// clamped to the grid, with x from the grid's left edge.
    fn drag_point(&self, term: &term::Terminal, x: f64, y: f64) -> Option<DragPoint> {
        let (cw, ch) = self.cell_size()?;
        let pad = self.pad.get();
        let (px, py) = (x - f64::from(pad.left), y - f64::from(pad.top));
        let col = ((px / f64::from(cw)).floor().max(0.0) as u16).min(term.cols() - 1);
        let row = ((py / f64::from(ch)).floor().max(0.0) as u16).min(term.rows() - 1);
        Some(DragPoint { cell: Point { line: term.view_top() + u64::from(row), col }, x: px })
    }

    /// Reports a mouse event to the program if it asked for them; returns
    /// whether it does.
    fn report(&self, button: Option<mouse::Button>, action: mouse::Action, mods: mouse::Mods) -> bool {
        // tmux keeps the mouse from the program of a pane in copy mode.
        if self.in_copy_mode() {
            return false;
        }
        let Some(shared) = self.draw.borrow().shared.clone() else { return false };
        let term = shared.term.lock();
        let modes = term.modes();
        if modes.mouse_mode == term::MouseMode::None {
            return false;
        }
        let (cell, pixels) = self.pointer_cell(&term);
        drop(term);
        let mut bytes = Vec::new();
        mouse::encode(&mut bytes, modes.mouse_mode, modes.mouse_encoding, mouse::Event { button, action, mods, cell, pixels });
        shared.write(&bytes);
        true
    }

    fn reporting(&self) -> bool {
        self.shown(|term| term.modes().mouse_mode != term::MouseMode::None) == Some(true)
    }

    /// ghostty's mouseButtonCallback for a press at (`x`, `y`) in the pane.
    pub fn button_pressed(self: &Rc<Self>, button: Button, x: f64, y: f64, mods: mouse::Mods) {
        self.set_bell_ringing(false);
        self.pointer.set((x, y));
        let focused = self.focused.get();
        self.found.borrow_mut().focused = false;
        (self.handler)(Event::Focused { pane: self.pane });
        // A left click on an unfocused surface only focuses it.
        if !focused && button == Button::Left {
            self.suppress_left_release.set(true);
            return;
        }
        self.buttons.set(self.buttons.get() | 1 << button.number());
        if self.draw.borrow().shared.is_none() {
            return;
        }
        // shift+click extends the last left gesture after the click interval.
        if button == Button::Left && mods.shift {
            let g = self.gesture.borrow();
            let extend =
                g.count > 0 && self.has_selection() && g.last_press.is_some_and(|t| t.elapsed() > theme::CLICK_INTERVAL);
            drop(g);
            if extend {
                self.gesture.borrow_mut().left_down = true;
                self.drag_to(mods);
                return;
            }
        }
        if !mods.shift && self.reporting() {
            self.set_selection(None);
            *self.gesture.borrow_mut() = Gesture::default();
            self.report(Some(button.mouse()), mouse::Action::Press, mods);
            return;
        }
        match button {
            Button::Left => {
                let cw = f64::from(self.cell_size().map_or(1, |c| c.0));
                let Some(Some(selection)) = self.shown(|term| {
                    let point = self.drag_point(term, x, y)?;
                    let mut g = self.gesture.borrow_mut();
                    let repeat = g.last_press.is_some_and(|t| t.elapsed() <= theme::CLICK_INTERVAL)
                        && (x - g.first_px.0).hypot(y - g.first_px.1) <= cw;
                    g.count = if repeat { (g.count + 1).min(3) } else { 1 };
                    if !repeat {
                        g.first_px = (x, y);
                    }
                    g.last_press = Some(Instant::now());
                    g.click = Some(point);
                    g.left_down = true;
                    g.dragged = false;
                    g.output = g.count == 3 && mods.ctrl;
                    Some(match g.count {
                        1 => None,
                        // A double click on a URL selects all of it.
                        2 => links::url_at(term, point.cell).map(|(sel, _)| sel).or_else(|| selection::word(term, point.cell)),
                        _ if g.output => selection::output(term, point.cell),
                        _ => selection::line(term, point.cell, true),
                    })
                }) else {
                    return;
                };
                self.set_selection(selection);
            }
            Button::Middle => {
                (self.handler)(Event::PastePrimary);
            }
            Button::Right => {
                // ghostty selects the word under a right click outside the
                // selection and copies it to the primary selection.
                let hovered = self.hover.borrow().as_ref().map(|link| link.cells);
                let Some(Some(word)) = self.shown(|term| {
                    let point = self.drag_point(term, x, y)?;
                    let inside = term.selection().is_some_and(|s| s.contains(point.cell, term.cols()));
                    Some(if inside { None } else { hovered.or_else(|| selection::word(term, point.cell)) })
                }) else {
                    return;
                };
                if let Some(word) = word {
                    self.set_selection(Some(word));
                    self.copy_on_select();
                }
                (self.handler)(Event::ContextMenu { pane: self.pane, x, y });
            }
        }
    }

    /// ghostty's mouseButtonCallback for a release.
    pub fn button_released(self: &Rc<Self>, button: Button, x: f64, y: f64, mods: mouse::Mods) {
        self.pointer.set((x, y));
        self.buttons.set(self.buttons.get() & !(1 << button.number()));
        if button == Button::Left && self.suppress_left_release.replace(false) {
            return;
        }
        if button == Button::Left {
            self.gesture.borrow_mut().left_down = false;
            self.stop_autoscroll();
        }
        if !mods.shift && self.report(Some(button.mouse()), mouse::Action::Release, mods) {
            return;
        }
        if button == Button::Left && self.has_selection() {
            self.copy_on_select();
        }
        // ghostty opens the hovered link on a left release that did not drag,
        // or else moves the cursor to a click at the prompt.
        if button == Button::Left && !self.gesture.borrow().dragged {
            let target = self.hover.borrow().as_ref().map(|link| link.target.clone());
            match target {
                Some(target) => self.open_link(&target),
                None => self.prompt_click(x, y),
            }
        }
    }

    /// ghostty's maybePromptClick (cursor-click-to-move): with the shell's
    /// click option, the cursor at the prompt, a counted click that did not
    /// drag or select, at or below the current prompt.
    fn prompt_click(&self, x: f64, y: f64) {
        if self.gesture.borrow().count == 0 || self.has_selection() || self.in_copy_mode() {
            return;
        }
        let Some(shared) = self.draw.borrow().shared.clone() else { return };
        let term = shared.term.lock();
        let Some(mode) = term.prompt_click() else { return };
        if !term.cursor_at_prompt() {
            return;
        }
        let Some(click) = self.drag_point(&term, x, y).map(|p| p.cell) else { return };
        let screen_top = term.end_line() - u64::from(term.rows());
        let cursor = Point { line: screen_top + u64::from(term.cursor().y), col: term.cursor().x };
        let Some(prompt) = (term.first_line()..=cursor.line).rev().find(|&l| term.line_prompt(l) == term::PromptMark::Prompt)
        else {
            return;
        };
        if click < (Point { line: prompt, col: 0 }) {
            return;
        }
        let mut bytes = Vec::new();
        match mode {
            term::PromptClick::Absolute | term::PromptClick::Relative => {
                let row = match mode {
                    term::PromptClick::Absolute => click.line - term.view_top() + 1,
                    _ => click.line - prompt + 1,
                };
                bytes.extend_from_slice(format!("\x1b[<0;{};{row}M", click.col + 1).as_bytes());
            }
            term::PromptClick::Cl => {
                let app = term.modes().app_cursor;
                let (left, right) = selection::prompt_click_move(&term, cursor, click);
                let (l, r): (&[u8], &[u8]) = if app { (b"\x1bOD", b"\x1bOC") } else { (b"\x1b[D", b"\x1b[C") };
                for _ in 0..left {
                    bytes.extend_from_slice(l);
                }
                for _ in 0..right {
                    bytes.extend_from_slice(r);
                }
            }
        }
        drop(term);
        if !bytes.is_empty() {
            shared.write(&bytes);
        }
    }

    /// ghostty's cursorPosCallback at (`x`, `y`) in the pane: motion
    /// reports, or dragging the selection with the left button.
    pub fn pointer_moved(self: &Rc<Self>, x: f64, y: f64, mods: mouse::Mods) {
        self.pointer.set((x, y));
        // GTK's overlay scrollbar shows when the pointer moves over the pane.
        if !self.scrollbar_shown(Instant::now()) {
            self.sync_scrollbar();
        }
        self.mods.set(mods);
        self.update_hover();
        let held = self.buttons.get();
        if self.reporting() && !(mods.shift && held != 0) {
            let button = [Button::Left, Button::Middle, Button::Right].into_iter().find(|b| held & 1 << b.number() != 0);
            self.report(button.map(Button::mouse), mouse::Action::Motion, mods);
            return;
        }
        if self.gesture.borrow().left_down && !self.suppress_left_release.get() {
            self.drag_to(mods);
        }
    }

    /// The modifiers held changed: the link hover and the pointer follow.
    pub fn modifiers_changed(&self, mods: mouse::Mods) {
        self.mods.set(mods);
        self.update_hover();
        self.update_cursor();
    }

    /// Selects from the last left click to the pointer by the gesture's unit,
    /// scrolling while the pointer is above or below the surface.
    fn drag_to(self: &Rc<Self>, mods: mouse::Mods) {
        let (x, y) = self.pointer.get();
        let height = f64::from(self.rect.get().3);
        if y <= 1.0 {
            self.start_autoscroll(true, mods);
        } else if y > height - 1.0 {
            self.start_autoscroll(false, mods);
        } else {
            self.stop_autoscroll();
        }
        let Some(Some(selection)) = self.shown(|term| {
            let drag = self.drag_point(term, x, y)?;
            let g = self.gesture.borrow();
            let click = g.click?;
            Some(match g.count {
                1 => {
                    let cw = self.cell_size().map_or(1, |c| c.0);
                    selection::drag_cells(term, click, drag, mods.ctrl && mods.alt, cw)
                }
                2 => selection::drag_words(term, click.cell, drag.cell),
                _ if g.output => selection::drag_output(term, click.cell, drag.cell),
                _ => selection::drag_lines(term, click.cell, drag.cell),
            })
        }) else {
            return;
        };
        if selection.is_some() {
            self.gesture.borrow_mut().dragged = true;
        }
        self.set_selection(selection);
    }

    /// ghostty's selection scroll: one row every 15ms while dragging past
    /// the top or the bottom.
    fn start_autoscroll(self: &Rc<Self>, up: bool, mods: mouse::Mods) {
        if self.autoscroll.borrow().as_ref().is_some_and(|&(_, u)| u == up) {
            return;
        }
        self.stop_autoscroll();
        let weak = Rc::downgrade(self);
        let id = mainloop::timeout(theme::SELECTION_SCROLL, move || {
            let Some(s) = weak.upgrade() else { return false };
            // The copy mode's view moves only with its cursor.
            if let Some(shared) = s.draw.borrow().shared.clone()
                && !s.in_copy_mode()
            {
                shared.term.lock().scroll_view(if up { 1 } else { -1 });
            }
            s.draw.borrow_mut().full = true;
            s.sync_scrollbar();
            s.drag_to(mods);
            true
        });
        *self.autoscroll.borrow_mut() = Some((id, up));
    }

    fn stop_autoscroll(&self) {
        if let Some((id, _)) = self.autoscroll.take() {
            id.remove();
        }
    }

    /// ghostty's link hover: with exactly ctrl held (shift too while a
    /// program reports the mouse), the link under the pointer is underlined
    /// and its target (a hyperlink's URI) shown at the bottom.
    fn update_hover(&self) {
        let m = self.mods.get();
        let reporting = self.reporting();
        let wanted = m.ctrl && !m.alt && (!m.shift || reporting);
        let link = wanted
            .then(|| {
                self.shown(|term| {
                    let (x, y) = self.pointer.get();
                    let point = self.drag_point(term, x, y)?;
                    links::link_at(term, point.cell)
                })
                .flatten()
            })
            .flatten();
        if *self.hover.borrow() == link {
            return;
        }
        *self.hover.borrow_mut() = link;
        self.draw.borrow_mut().full = true;
        self.queue_render();
        self.update_cursor();
    }

    /// ghostty's processLinks and openUrl: a relative path that exists under
    /// the terminal's directory opens resolved; others as they are.
    fn open_link(&self, text: &str) {
        let pwd = self.draw.borrow().shared.as_ref().and_then(|s| s.term.lock().reported_cwd().map(str::to_owned));
        let absolute = |p: &str| std::path::Path::new(p).is_absolute();
        let resolved = (!absolute(text))
            .then(|| pwd.map(|dir| resolve_path(&dir, text)))
            .flatten()
            .filter(|p| std::path::Path::new(p).exists());
        open_default(resolved.unwrap_or_else(|| text.to_owned()));
    }

    /// ghostty's mouse shape: the terminal's (OSC 22, or an arrow while it
    /// reports the mouse), overridden by modifiers (keyToMouseShape):
    /// shift shows text, and the rectangle-select chord a crosshair.
    pub fn update_cursor(&self) {
        let Some((shape, reporting)) = self.shown(|term| (term.mouse_shape(), term.modes().mouse_mode != term::MouseMode::None))
        else {
            return;
        };
        let m = self.mods.get();
        let rectangle = m.ctrl && m.alt;
        let name = match (reporting, m.shift, rectangle) {
            _ if self.hover.borrow().is_some() => "pointer",
            (true, true, true) | (false, _, true) => "crosshair",
            (_, true, _) => "text",
            _ => shape,
        };
        self.cursor.set(name);
    }

    /// The CSS name of the pointer's shape over the terminal.
    pub fn cursor(&self) -> &'static str {
        self.cursor.get()
    }

    /// Moves the view `delta` lines up into the scrollback (negative: down)
    /// as far as it goes; returns whether it moved.
    fn scroll_view(&self, delta: impl FnOnce(&term::Terminal) -> isize) -> bool {
        {
            let mut d = self.draw.borrow_mut();
            let Some(shared) = d.shared.clone() else { return false };
            let mut term = shared.term.lock();
            let before = term.view_offset();
            let delta = delta(&term);
            term.scroll_view(delta);
            if term.view_offset() == before {
                return false;
            }
            d.full = true;
        }
        self.queue_render();
        true
    }

    /// ghostty's scroll_page_up and _down, scroll_to_top and _bottom (also
    /// scroll-to-bottom on a keystroke that writes to the PTY) and
    /// jump_to_prompt.
    pub fn scroll(&self, scroll: Scroll) {
        if self.scroll_view(|term| bindings::scroll_delta(term, scroll)) {
            self.sync_scrollbar();
        }
    }

    /// ghostty's setScrollbar: the scrollbar shows the new position for a
    /// while.
    pub fn sync_scrollbar(&self) {
        self.scrollbar_until.set(Some(Instant::now() + SCROLLBAR_SHOWN));
        self.queue_render();
    }

    /// The pointer is over the scrollbar, or left it.
    pub fn set_scrollbar_over(&self, over: bool) {
        if self.scrollbar_over.replace(over) != over {
            self.queue_render();
        }
    }

    /// Whether the scrollbar shows at `now`, forgetting a time that passed
    /// so that it no longer asks the window to draw.
    fn scrollbar_shown(&self, now: Instant) -> bool {
        let shown = self.scrollbar_until.get().is_some_and(|until| now < until);
        if !shown {
            self.scrollbar_until.set(None);
        }
        shown || self.scrollbar_over.get()
    }

    /// The scrollback position: the top row shown, the rows there are and
    /// the rows shown; none without scrollback.
    pub fn scrollbar(&self) -> Option<(usize, usize, usize)> {
        let d = self.draw.borrow();
        let term = d.shared.as_ref()?.term.lock();
        let history = term.history_len();
        let rows = usize::from(term.rows());
        (history > 0).then(|| (history - term.view_offset(), history + rows, rows))
    }

    /// ghostty's scroll_to_row from the scrollbar: `value` is the top row.
    pub fn scroll_to_row(&self, value: f64) {
        self.scroll_view(|term| {
            let history = term.history_len();
            let row = (value.round().max(0.0) as usize).min(history);
            (history - row) as isize - term.view_offset() as isize
        });
        self.sync_scrollbar();
    }

    /// ghostty's start_search: shows the search box and focuses its entry
    /// with the query selected. Opening it searches anew for the query the
    /// entry kept from the last search, as for a changed query.
    pub fn start_search(&self) {
        let query = {
            let mut search = self.search.borrow_mut();
            let opened = !search.open;
            search.open = true;
            search.entry.select_all();
            opened.then(|| search.entry.text().to_owned())
        };
        self.found.borrow_mut().focused = true;
        if let Some(query) = query {
            self.run_search(&query);
        }
        self.queue_render();
    }

    /// ghostty's end_search: hides the box, forgets the matches and their
    /// highlights (the entry keeps the query), and gives the terminal the focus.
    pub fn end_search(&self) {
        self.search.borrow_mut().open = false;
        self.search.borrow_mut().count.clear();
        if let Some(timer) = std::mem::take(&mut *self.found.borrow_mut()).timer {
            timer.remove();
        }
        self.draw.borrow_mut().full = true;
        self.queue_render();
    }

    /// The search box has the keyboard focus.
    pub fn search_focused(&self) -> bool {
        self.search.borrow().open && self.found.borrow().focused
    }

    /// A click in the search box gives it the focus.
    pub fn focus_search(&self, focused: bool) {
        self.found.borrow_mut().focused = focused;
        self.queue_render();
    }

    /// Searches the terminal for `query`: anew when it changed (ghostty's
    /// search action), showing the current match, or again for new output.
    pub fn run_search(&self, query: &str) {
        let Some(shared) = self.draw.borrow().shared.clone() else { return };
        let mut term = shared.term.lock();
        let matches = term.search(query);
        let bottom = term.view_top() + u64::from(term.rows()) - 1;
        let mut found = self.found.borrow_mut();
        found.ran = Some(Instant::now());
        let changed = found.update(query, matches, bottom);
        let scrolled = changed && found.current_match().is_some_and(|m| search::reveal(&mut term, m));
        drop(term);
        let label = found.label();
        drop(found);
        self.show_found(&label, scrolled);
    }

    /// ghostty's navigate_search: the next older match (up) or newer one,
    /// wrapping around, scrolled into view.
    pub fn navigate_search(&self, older: bool) {
        let Some(shared) = self.draw.borrow().shared.clone() else { return };
        let mut found = self.found.borrow_mut();
        found.step(older);
        let scrolled = found.current_match().is_some_and(|m| search::reveal(&mut shared.term.lock(), m));
        let label = found.label();
        drop(found);
        self.show_found(&label, scrolled);
    }

    fn show_found(&self, label: &str, scrolled: bool) {
        self.search.borrow_mut().count = label.to_owned();
        self.draw.borrow_mut().full = true;
        self.queue_render();
        if scrolled {
            self.sync_scrollbar();
        }
    }

    /// New output or a new size runs an open search again, at most every
    /// SEARCH_REFRESH; nothing happens while nothing is searched for.
    pub fn refresh_search(self: &Rc<Self>) {
        let mut found = self.found.borrow_mut();
        if found.query.is_empty() || found.timer.is_some() {
            return;
        }
        let wait = found.ran.map_or(Duration::ZERO, |ran| theme::SEARCH_REFRESH.saturating_sub(ran.elapsed()));
        let weak = Rc::downgrade(self);
        found.timer = Some(mainloop::timeout_once(wait, move || {
            let Some(s) = weak.upgrade() else { return };
            let query = {
                let mut found = s.found.borrow_mut();
                found.timer = None;
                found.query.clone()
            };
            s.run_search(&query);
        }));
    }

    /// ghostty's scrollCallback for the vertical wheel, with GTK's delta:
    /// detents of a wheel, or a touchpad's logical pixels with `precision`.
    /// Rows from the wheel (three per detent, scaled; touchpad deltas times
    /// ten) go as cursor keys on the alternate screen of a program that wants
    /// no mouse, as wheel reports to one that does, or else scroll the view.
    pub fn wheel(&self, dy: f64, precision: bool, mods: mouse::Mods) {
        let (Some(renderer_cell), Some(shared)) = (self.cell_size(), self.draw.borrow().shared.clone()) else {
            return;
        };
        let scale = self.font_scale.get();
        let multiplier = if precision { 10.0 } else { 1.0 };
        let yoff = dy * scale * -multiplier;
        let cell = f64::from(renderer_cell.1);
        let adjusted = if precision { yoff * theme::SCROLL_PRECISION } else { yoff * cell * theme::SCROLL_DISCRETE };
        let pending = self.pending_scroll.get() + adjusted;
        if pending.abs() < cell {
            self.pending_scroll.set(pending);
            return;
        }
        let amount = pending / cell;
        self.pending_scroll.set(pending - amount * cell);
        let delta = amount.trunc() as isize;
        if self.in_copy_mode() {
            let lines = u32::try_from(delta.unsigned_abs()).unwrap_or(u32::MAX);
            (self.handler)(Event::CopyWheel { pane: self.pane, up: delta > 0, lines });
            return;
        }
        let mut term = shared.term.lock();
        let modes = term.modes();
        let mut bytes = Vec::new();
        let reports = modes.mouse_mode != term::MouseMode::None;
        if reports || (modes.alt_screen && modes.alternate_scroll) {
            drop(term);
            self.set_selection(None);
            term = shared.term.lock();
        }
        if modes.alt_screen && modes.mouse_mode == term::MouseMode::None && modes.alternate_scroll {
            let seq: &[u8] = match (delta > 0, modes.app_cursor) {
                (true, true) => b"\x1bOA",
                (true, false) => b"\x1b[A",
                (false, true) => b"\x1bOB",
                (false, false) => b"\x1b[B",
            };
            for _ in 0..delta.unsigned_abs() {
                bytes.extend_from_slice(seq);
            }
        } else if modes.mouse_mode != term::MouseMode::None {
            let (cell, pixels) = self.pointer_cell(&term);
            let button = if delta > 0 { mouse::Button::Four } else { mouse::Button::Five };
            let event = mouse::Event { button: Some(button), action: mouse::Action::Press, mods, cell, pixels };
            for _ in 0..delta.unsigned_abs() {
                mouse::encode(&mut bytes, modes.mouse_mode, modes.mouse_encoding, event);
            }
        } else {
            term.scroll_view(delta);
            drop(term);
            self.draw.borrow_mut().full = true;
            self.queue_render();
            self.sync_scrollbar();
            return;
        }
        drop(term);
        shared.write(&bytes);
    }

    /// ghostty's ecMouseScrollHorizontal with GTK's delta: a touchpad swipe
    /// (`precision`, logical pixels) past 120 switches tabs (negative to the
    /// next), forgotten after 500ms without input; a tilted wheel is
    /// reported as buttons 6 and 7 to a program that asks for the mouse.
    pub fn horizontal_scroll(self: &Rc<Self>, dx: f64, precision: bool, mods: mouse::Mods) {
        if precision {
            if let Some(id) = self.swipe_reset.take() {
                id.remove();
            }
            let pending = self.pending_swipe.get() + dx;
            if pending.abs() < theme::SWIPE_TAB {
                self.pending_swipe.set(pending);
                let weak = Rc::downgrade(self);
                let id = mainloop::timeout_once(theme::SWIPE_RESET, move || {
                    if let Some(s) = weak.upgrade() {
                        s.swipe_reset.take();
                        s.pending_swipe.set(0.0);
                    }
                });
                *self.swipe_reset.borrow_mut() = Some(id);
                return;
            }
            self.pending_swipe.set(0.0);
            (self.handler)(Event::SwipeTab { next: pending < 0.0 });
            return;
        }
        let delta = (-dx * self.font_scale.get()).round() as i64;
        if delta == 0 {
            return;
        }
        let button = if delta > 0 { mouse::Button::Six } else { mouse::Button::Seven };
        for _ in 0..delta.unsigned_abs() {
            if !self.report(Some(button), mouse::Action::Press, mods) {
                return;
            }
        }
    }

    /// The grid cell under the pointer, clamped to the grid, and the
    /// pointer's position from the grid's origin in device pixels.
    fn pointer_cell(&self, term: &term::Terminal) -> ((u16, u16), (i32, i32)) {
        let Some((cw, ch)) = self.cell_size() else { return ((0, 0), (0, 0)) };
        let pad = self.pad.get();
        let (x, y) = self.pointer.get();
        let (px, py) = (x - f64::from(pad.left), y - f64::from(pad.top));
        let col = (px / f64::from(cw)).floor().max(0.0) as u16;
        let row = (py / f64::from(ch)).floor().max(0.0) as u16;
        let cell = (col.min(term.cols().saturating_sub(1)), row.min(term.rows().saturating_sub(1)));
        (cell, (px.round() as i32, py.round() as i32))
    }

    /// The input method's preedit, drawn at the cursor; none ends it.
    pub fn set_preedit(&self, text: Option<String>) {
        let text = text.filter(|t| !t.is_empty());
        if text.is_some() {
            self.set_selection(None);
        }
        if *self.preedit.borrow() != text {
            *self.preedit.borrow_mut() = text;
            self.draw.borrow_mut().full = true;
            self.queue_render();
        }
    }

    /// ghostty's updateImePosition: the candidate window goes below the
    /// middle of the cursor cell; (x, y, width, height) in the window.
    pub fn ime_area(&self) -> Option<(i32, i32, u32, u32)> {
        let (cw, ch) = self.cell_size()?;
        let d = self.draw.borrow();
        let shared = d.shared.as_ref()?;
        let pad = self.pad.get();
        let (x, y) = {
            let term = shared.term.lock();
            let cursor = term.cursor();
            (u32::from(cursor.x), u32::from(cursor.y))
        };
        let (rx, ry, _, _) = self.rect.get();
        let px = rx + (x * cw + pad.left + cw / 2) as i32;
        let top = ry + (y * ch + pad.top) as i32;
        Some((px, top, 1, ch))
    }

    /// ghostty's setBellRinging: a focused surface never starts ringing.
    pub fn set_bell_ringing(&self, ringing: bool) {
        if ringing && self.focused.get() {
            return;
        }
        if self.bell.replace(ringing) != ringing {
            (self.handler)(Event::BellChanged);
        }
    }

    pub fn bell_ringing(&self) -> bool {
        self.bell.get()
    }

    /// ghostty's sendDesktopNotification.
    pub fn send_desktop_notification(&self, title: &str, body: &str) {
        self.notifications.send(self.focused.get(), title, body);
    }

    /// ghostty's setProgressReport with progress-style = true: any report
    /// but a removal shows the bar until the next one or for 15 seconds.
    pub fn set_progress_report(self: &Rc<Self>, report: term::ProgressReport) {
        use term::ProgressState;
        if let Some(timer) = self.progress_timer.take() {
            timer.remove();
        }
        let fraction = |progress: u8| f64::from(progress.min(100)) / 100.0;
        let old = self.progress.get();
        let pulse = || Progress { fraction: None, error: false, since: old.filter(|p| p.fraction.is_none()).map_or_else(Instant::now, |p| p.since) };
        let bar = match report.state {
            ProgressState::Remove => {
                self.progress.set(None);
                self.queue_render();
                return;
            }
            ProgressState::Set | ProgressState::Error => {
                let error = report.state == ProgressState::Error;
                match report.progress {
                    Some(progress) => Progress { fraction: Some(fraction(progress)), error, since: Instant::now() },
                    None => Progress { error, ..pulse() },
                }
            }
            ProgressState::Indeterminate => pulse(),
            ProgressState::Pause => match (report.progress, old) {
                (Some(progress), _) => Progress { fraction: Some(fraction(progress)), error: false, since: Instant::now() },
                (None, Some(old)) => old,
                (None, None) => Progress { fraction: Some(0.0), error: false, since: Instant::now() },
            },
        };
        self.progress.set(Some(bar));
        self.queue_render();
        let weak = Rc::downgrade(self);
        let timer = mainloop::timeout_once(theme::PROGRESS_TIMEOUT, move || {
            if let Some(s) = weak.upgrade() {
                s.progress_timer.take();
                s.set_progress_report(term::ProgressReport { state: ProgressState::Remove, progress: None });
            }
        });
        *self.progress_timer.borrow_mut() = Some(timer);
    }

    /// ghostty's childExited on the surface: the banner tells how the
    /// child ended.
    pub fn show_child_exited(&self, code: u32) {
        self.exited.set(Some(code));
        self.queue_render();
    }

    /// The banner's Close button.
    pub fn close_exited(&self) {
        (self.handler)(Event::ChildExitedClose { pane: self.pane });
    }

    /// ghostty's start_command message (OSC 133;C).
    pub fn start_command(&self) {
        self.command_timer.set(Some(Instant::now()));
    }

    /// ghostty's stop_command message (OSC 133;D) and commandFinished with
    /// notify-on-command-finish = never and its action = bell: whether the
    /// bell rings for the command that just finished.
    pub fn stop_command(&self) -> bool {
        let Some(started) = self.command_timer.take() else { return false };
        // The next command finished, however long it took.
        let notify = self.notify_next_command.replace(false);
        notify && started.elapsed() > theme::NOTIFY_COMMAND_AFTER
    }

    /// ghostty's surface.notify-on-next-command-finish toggle.
    pub fn toggle_notify_next_command(&self) {
        self.notify_next_command.set(!self.notify_next_command.get());
    }

    pub fn notify_next_command(&self) -> bool {
        self.notify_next_command.get()
    }

    pub fn set_password_input(&self, on: bool) {
        if self.password.replace(on) != on {
            self.queue_render();
        }
    }

    pub fn cell_size(&self) -> Option<(u32, u32)> {
        self.fonts.borrow().as_ref().map(|f| (f.cell_width, f.cell_height))
    }

    pub fn scale(&self) -> f64 {
        self.font_scale.get()
    }

    /// What `width` x `height` device pixels would hold: what a program can
    /// start in before the window is shown.
    pub fn estimate(&self, width: u32, height: u32) -> Option<Estimate> {
        let cell = self.cell_size()?;
        let config = self.config.borrow();
        let pad = explicit_padding(&config, self.font_scale.get());
        let grid = layout(width, height, cell, pad, config.window_padding_balance).0;
        Some(Estimate { grid, cell, padding: (pad.left + pad.right, pad.top + pad.bottom) })
    }

    /// The grid this surface's fonts would fit in `width` x `height` device
    /// pixels.
    pub fn grid(&self, width: u32, height: u32) -> Option<(u16, u16)> {
        let config = self.config.borrow();
        let pad = explicit_padding(&config, self.font_scale.get());
        Some(layout(width, height, self.cell_size()?, pad, config.window_padding_balance).0)
    }

    /// Draws the pane into its rectangle of `target`.
    pub fn render(&self, gpu: &Gpu, format: wgpu::TextureFormat, target: &mut Target) {
        #[cfg(test)]
        self.renders.set(self.renders.get() + 1);
        let Some(fonts) = self.fonts.borrow().clone() else { return };
        let mut d = self.draw.borrow_mut();
        let d = &mut *d;
        let renderer = d.renderer.get_or_insert_with(|| Renderer::new(gpu, format, fonts));
        let (x, y, w, h) = self.rect.get();
        let viewport = (x, y, w, h);
        let Some(grid) = d.frame.grids.first_mut() else { return };
        let focused = self.focused.get();
        if let Some(shared) = &d.shared
            && let Some(mode) = self.copy.borrow_mut().as_mut()
        {
            d.frame.cursors.clear();
            // The I/O thread wakes the application again once this is clear.
            shared.dirty.store(false, std::sync::atomic::Ordering::Release);
            let (marks, current) = mode.marks();
            let (x, y) = mode.cursor();
            let term = mode.term_mut();
            let selection = term.selection();
            let config = self.config.borrow();
            compose::copy_pane(grid, term, d.full, &marks, current, selection.as_ref(), &config);
            grid.extend = compose::padding_extend(term, config.window_padding_color);
            if let Some(link) = self.hover.borrow().as_ref() {
                compose::underline(grid, term, link);
            }
            if !focused || d.blink_on {
                d.frame.cursors.extend(compose::copy_cursor(term, 0, x, y, focused, &config));
            }
        } else if let Some(shared) = &d.shared {
            use std::sync::atomic::Ordering;
            shared.dirty.store(false, Ordering::Release);
            shared.want_lock.store(true, Ordering::Release);
            let mut term = shared.term.lock();
            shared.want_lock.store(false, Ordering::Release);
            // ghostty draws nothing new during a synchronized update (DECSET
            // 2026), and ends one that lasted a second.
            if let Some(begun) = term.sync_begun() {
                let left = SYNC_TIMEOUT.saturating_sub(begun.elapsed());
                if !left.is_zero() {
                    drop(term);
                    self.redraw_after(left);
                    renderer.draw(gpu, target, &mut d.frame, viewport, true);
                    return;
                }
                term.end_sync();
            }
            d.frame.cursors.clear();
            let selection = term.selection();
            let found = self.found.borrow();
            let config = self.config.borrow();
            compose::copy_pane(grid, &mut term, d.full, &found.matches, found.current, selection.as_ref(), &config);
            grid.extend = compose::padding_extend(&term, config.window_padding_color);
            if let Some(link) = self.hover.borrow().as_ref() {
                compose::underline(grid, &term, link);
            }
            let preedit = self.preedit.borrow();
            let cursor = if let Some(text) = preedit.as_deref() {
                // ghostty draws the preedit over the cursor's row and no cursor.
                compose::preedit(grid, &term, text);
                None
            } else if self.password.get() {
                compose::lock_cursor(&term, 0, &config)
            } else if !focused || !term.cursor().blinking || d.blink_on {
                compose::pane_cursor(&term, 0, focused, &config)
            } else {
                None
            };
            d.frame.cursors.extend(cursor);
        }
        d.full = false;
        renderer.draw(gpu, target, &mut d.frame, viewport, true);
    }

    /// Draws again when a synchronized update times out, unless a timer for
    /// one is set.
    fn redraw_after(&self, left: Duration) {
        if self.sync_timer.replace(true) {
            return;
        }
        let (timer, needs_draw) = (self.sync_timer.clone(), self.needs_draw.clone());
        mainloop::timeout_once(left, move || {
            timer.set(false);
            needs_draw.set(true);
        });
    }

    /// What the window draws over the pane now.
    pub fn overlays(&self) -> Overlays {
        let now = Instant::now();
        let config = self.config.borrow();
        let search = self.search.borrow().open;
        let veil = (self.split.get() && !self.focused.get() && !search).then(|| {
            let fill = config.scheme.unfocused_split_fill.unwrap_or(config.scheme.background);
            ([fill.r, fill.g, fill.b], 1.0 - config.unfocused_split_opacity)
        });
        let url = self.hover.borrow().as_ref().map(|link| {
            let (x, _) = self.pointer.get();
            (link.target.clone(), x < f64::from(self.rect.get().2) / 2.0)
        });
        let prompt = self.copy_prompt.borrow().clone();
        let copy_label = prompt.or_else(|| self.copy.borrow().as_ref().and_then(CopyMode::position));
        let scrollbar = self.scrollbar_shown(now).then(|| self.scrollbar()).flatten();
        Overlays {
            veil,
            progress: self.progress.get(),
            exited: self.exited.get(),
            resize: self.resize_until.get().filter(|&until| now < until).map(|_| self.size.get()),
            url,
            copy_label,
            search,
            scrollbar,
            drop: self.drop.get(),
            split: self.split.get(),
        }
    }

    /// When an overlay changes next by itself (the scrollbar fading, the
    /// progress bar pulsing), for the window to draw again then.
    pub fn next_change(&self) -> Option<Instant> {
        let pulse = self.progress.get().filter(|p| p.fraction.is_none()).map(|_| Instant::now() + Duration::from_millis(50));
        [self.scrollbar_until.get(), pulse].into_iter().flatten().min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_resolve_like_zig() {
        assert_eq!(resolve_path("/a/b", "./c"), "/a/b/c");
        assert_eq!(resolve_path("/a/b/", "../c//d"), "/a/c/d");
        assert_eq!(resolve_path("/", "../x"), "/x");
    }

    #[test]
    fn padding_from_points_and_balanced_as_ghostty() {
        let config = Config { window_padding_x: (3, 6), window_padding_y: (0, 12), ..Config::default() };
        let pad = explicit_padding(&config, 2.0);
        assert_eq!(pad, Padding { top: 0, bottom: 32, left: 8, right: 16 });
        assert_eq!(explicit_padding(&Config::default(), 1.0), Padding { top: 2, bottom: 2, left: 2, right: 2 });
        // 100 x 107 pixels of 10 x 20 cells inside 2 pixels on every side.
        let two = Padding { top: 2, bottom: 2, left: 2, right: 2 };
        assert_eq!(layout(100, 107, (10, 20), two, PaddingBalance::False), ((9, 5), two));
        let equal = Padding { top: 3, bottom: 3, left: 5, right: 5 };
        assert_eq!(layout(100, 107, (10, 20), two, PaddingBalance::Equal), ((9, 5), equal));
        // true keeps the top within half the side padding and a cell.
        let tall = layout(100, 199, (10, 20), two, PaddingBalance::True);
        assert_eq!(tall, ((9, 9), Padding { top: 7, bottom: 11, left: 5, right: 5 }));
        assert_eq!(layout(5, 5, (10, 20), two, PaddingBalance::Equal).0, (1, 1));
    }

    #[test]
    fn a_scrollbar_that_went_asks_for_no_more_frames() {
        let surface = Surface::new(0, Rc::new(Config::default()), 12.0, 1.0, Rc::new(|_| false));
        surface.sync_scrollbar();
        assert!(surface.next_change().is_some_and(|at| at > Instant::now()));
        surface.scrollbar_until.set(Some(Instant::now() - Duration::from_millis(1)));
        // The frame drawn once the time passed hides it, and none follows.
        surface.overlays();
        assert_eq!(surface.next_change(), None);
        // The pointer over it keeps it without a timer.
        surface.set_scrollbar_over(true);
        assert!(surface.scrollbar_shown(Instant::now()));
        assert_eq!(surface.next_change(), None);
    }

    #[test]
    fn drops_go_to_the_nearest_side() {
        assert_eq!(drop_direction(1.0, 50.0, 100.0, 100.0), Direction::Left);
        assert_eq!(drop_direction(99.0, 50.0, 100.0, 100.0), Direction::Right);
        assert_eq!(drop_direction(50.0, 2.0, 100.0, 100.0), Direction::Up);
        assert_eq!(drop_direction(50.0, 98.0, 100.0, 100.0), Direction::Down);
    }
}
