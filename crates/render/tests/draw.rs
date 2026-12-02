//! Frames drawn into offscreen targets, checked pixel by pixel against what
//! the OpenGL renderer drew: the expected glyph pixels come from the fonts'
//! own bitmaps.

use std::sync::OnceLock;

use font::{Fonts, face_for};
use render::frame::{
    CLUSTER, CursorStyle, Extend, Frame, FrameCell, FrameCursor, Grid, Rect, STRIKE, TRANSLUCENT, WIDE,
};
use render::{Gpu, Renderer, Target, underline};
use term::Underline;

const OPACITY: u8 = 204;
const WINDOW: [u8; 4] = [40, 44, 52, 255];
const PANE: [u8; 4] = [10, 60, 10, 255];
const RED: [u8; 4] = [200, 30, 30, 255];
const BLUE: [u8; 4] = [30, 30, 200, 255];
const WHITE: [u8; 4] = [255, 255, 255, 255];
const GREEN: [u8; 4] = [0, 200, 0, 255];
const YELLOW: [u8; 4] = [220, 220, 0, 255];
const CYAN: [u8; 4] = [0, 220, 220, 255];
const ORANGE: [u8; 4] = [255, 128, 0, 255];
const BLACK: [u8; 4] = [0, 0, 0, 255];

fn gpu() -> &'static Gpu {
    static GPU: OnceLock<Gpu> = OnceLock::new();
    GPU.get_or_init(|| Gpu::new(None).expect("a GPU"))
}

fn fonts() -> Fonts {
    Fonts::new(font::DEFAULT_FAMILY, 12.0, 1.0).expect("the bundled font")
}

fn premultiply(c: [u8; 4], alpha: u8) -> [u8; 4] {
    let mul = |v: u8| ((u16::from(v) * u16::from(alpha) + 127) / 255) as u8;
    [mul(c[0]), mul(c[1]), mul(c[2]), alpha]
}

/// Premultiplied `src` over premultiplied `dst`.
fn over(src: [u8; 4], dst: [u8; 4]) -> [u8; 4] {
    let a = f32::from(src[3]) / 255.0;
    std::array::from_fn(|i| (f32::from(src[i]) + f32::from(dst[i]) * (1.0 - a)).round() as u8)
}

/// `color` at `coverage`, premultiplied.
fn covered(color: [u8; 4], coverage: u8) -> [u8; 4] {
    std::array::from_fn(|i| ((u16::from(color[i]) * u16::from(coverage) + 127) / 255) as u8)
}

struct Pixels {
    width: u32,
    data: Vec<u8>,
}

impl Pixels {
    fn of(target: &Target) -> Pixels {
        Pixels { width: target.size().0, data: target.pixels(gpu()) }
    }

    fn at(&self, x: i32, y: i32) -> [u8; 4] {
        let i = (y as usize * self.width as usize + x as usize) * 4;
        self.data[i..i + 4].try_into().expect("a pixel")
    }

    /// Asserts that the pixel at (`x`, `y`) is `expected`, or one off in a
    /// channel where blending rounds.
    #[track_caller]
    fn assert_near(&self, x: i32, y: i32, expected: [u8; 4]) {
        let got = self.at(x, y);
        assert!(
            got.iter().zip(expected).all(|(g, e)| g.abs_diff(e) <= 1),
            "({x}, {y}): {got:?}, expected {expected:?}"
        );
    }

    #[track_caller]
    fn assert_area(&self, (x, y, w, h): (i32, i32, i32, i32), expected: [u8; 4]) {
        for py in y..y + h {
            for px in x..x + w {
                assert_eq!(self.at(px, py), expected, "({px}, {py})");
            }
        }
    }

    /// Asserts that `ch`'s glyph in `fonts` is drawn in `fg` over `bg` in
    /// the cell whose top-left corner is at (`x`, `y`); returns how many of
    /// its pixels there are at least half covered.
    #[track_caller]
    fn assert_glyph(&self, fonts: &Fonts, bitmap: font::Bitmap, (x, y): (i32, i32), fg: [u8; 4], bg: [u8; 4]) -> usize {
        let (cw, ch) = (fonts.cell_width as i32, fonts.cell_height as i32);
        let (left, top) = (x + bitmap.left, y + fonts.baseline - bitmap.top);
        let mut inked = 0;
        for by in 0..bitmap.height as i32 {
            for bx in 0..bitmap.width as i32 {
                let (px, py) = (left + bx, top + by);
                if px < x || px >= x + cw || py < y || py >= y + ch {
                    continue;
                }
                let texel: [u8; 4] =
                    bitmap.rgba[((by * bitmap.width as i32 + bx) * 4) as usize..][..4].try_into().unwrap();
                let src = if bitmap.colored { texel } else { covered(fg, texel[3]) };
                inked += usize::from(texel[3] >= 128);
                self.assert_near(px, py, over(src, bg));
            }
        }
        inked
    }
}

/// An 8 x 2 grid in a pane at (2, 1), with its cells 3 px right of the
/// pane's left side and 2 px below its top, all of `PANE` and translucent.
fn grid(id: u32, (cw, ch): (u32, u32)) -> Grid {
    let mut grid = Grid::new(id, (2, 1, 8 * cw + 8, 2 * ch + 6), (5, 3), (8, 2), PANE);
    for y in 0..2 {
        grid.row_mut(y).iter_mut().for_each(|c| c.flags |= TRANSLUCENT);
    }
    grid
}

/// The top-left corner of cell (`x`, `y`) of `grid`.
fn cell(grid: (i32, i32), (cw, ch): (u32, u32), x: i32, y: i32) -> (i32, i32) {
    (grid.0 + x * cw as i32, grid.1 + y * ch as i32)
}

#[test]
fn cells_and_cursors_draw_like_the_opengl_renderer() {
    let fonts = fonts();
    let size = (fonts.cell_width, fonts.cell_height);
    let (cw, ch) = (size.0 as i32, size.1 as i32);
    let mut target = Target::offscreen(gpu(), 8 * size.0 + 14, 2 * size.1 + 10);
    let mut renderer = Renderer::new(gpu(), target.format(), fonts.clone());
    assert_eq!(renderer.cell_size(), size);

    let mut frame = Frame::new(WINDOW, OPACITY);
    let mut g = grid(1, size);
    let row = g.row_mut(0);
    row[0] = FrameCell { ch: 'M' as u32, fg: WHITE, ..FrameCell::blank(RED) };
    row[1].bg = BLUE;
    row[2] = FrameCell { underline: Underline::Single, fg: GREEN, ..row[2] };
    row[3] = FrameCell { flags: row[3].flags | STRIKE, fg: YELLOW, ..row[3] };
    row[4] = FrameCell { ch: 0x253C, fg: WHITE, ..row[4] };
    row[5] = FrameCell { ch: '\u{4E2D}' as u32, flags: row[5].flags | WIDE | STRIKE, fg: CYAN, ..row[5] };
    g.row_mut(1)[0] = FrameCell { ch: 'x' as u32, fg: WHITE, ..g.row(1)[0] };
    frame.grids.push(g);
    let cursor = |x, style, wide| FrameCursor { grid: 0, x, y: 1, style, color: ORANGE, text_color: BLACK, wide };
    frame.cursors = vec![
        cursor(0, CursorStyle::Block, false),
        cursor(2, CursorStyle::Bar, false),
        cursor(4, CursorStyle::Block, true),
    ];
    let viewport = (0, 0, target.size().0, target.size().1);
    renderer.draw(gpu(), &mut target, &mut frame, viewport, true);
    assert!((0..2).all(|y| !frame.grids[0].is_dirty(y)), "the drawn rows are clean");

    let p = Pixels::of(&target);
    let (window, pane) = (premultiply(WINDOW, OPACITY), premultiply(PANE, OPACITY));
    assert_eq!((p.at(0, 0), p.at(1, 1), p.at(2, 0)), (window, window, window));
    // The padding on each side of the cells.
    assert_eq!((p.at(2, 1), p.at(4, 2), p.at(5 + 8 * cw, 3), p.at(5, 3 + 2 * ch)), (pane, pane, pane, pane));
    let at = |x, y| cell((5, 3), size, x, y);

    // An opaque cell's glyph, from the font's bitmap.
    let bitmap = fonts.rasterize('M', face_for(false, false)).expect("M");
    assert!(p.assert_glyph(&fonts, bitmap, at(0, 0), WHITE, RED) > 0, "M is drawn");
    assert_eq!(p.at(at(0, 0).0, at(0, 0).1), RED);
    // A translucent cell takes the opacity.
    p.assert_area((at(1, 0).0, at(1, 0).1, cw, ch), premultiply(BLUE, OPACITY));
    // The single underline's sprite.
    let metrics = underline::Metrics {
        cell_width: size.0,
        cell_height: size.1,
        position: fonts.underline_y,
        thickness: fonts.underline_thickness as u32,
    };
    let sprite = underline::sprite(Underline::Single, metrics);
    let (ux, uy) = at(2, 0);
    p.assert_area((ux + sprite.left, uy + sprite.top, sprite.width as i32, sprite.height as i32), GREEN);
    assert_eq!(p.at(ux, uy + sprite.top - 1), pane);
    // The strikethrough, as thick as the underline.
    let (sx, sy) = at(3, 0);
    p.assert_area((sx, sy + fonts.strike_y, cw, fonts.underline_thickness), YELLOW);
    assert_eq!(p.at(sx, sy + fonts.strike_y - 1), pane);
    // Box drawing lines through the cell's middle.
    let (bx, by) = at(4, 0);
    let t = (ch / 16).max(1);
    let (mx, my) = ((cw - t) / 2, (ch - t) / 2);
    p.assert_area((bx + mx, by, t, ch), WHITE);
    p.assert_area((bx, by + my, cw, t), WHITE);
    assert_eq!(p.at(bx, by), pane);
    // A wide cell's strikethrough spans two cells.
    let (wx, wy) = at(5, 0);
    p.assert_area((wx, wy + fonts.strike_y, 2 * cw, fonts.underline_thickness), CYAN);
    assert_eq!(p.at(wx + 2 * cw + cw / 2, wy + fonts.strike_y), pane);

    // A block cursor, with the glyph under it in the text color.
    let (kx, ky) = at(0, 1);
    assert_eq!(p.at(kx, ky), ORANGE);
    let bitmap = fonts.rasterize('x', face_for(false, false)).expect("x");
    assert!(p.assert_glyph(&fonts, bitmap, (kx, ky), BLACK, ORANGE) > 0);
    // A bar cursor is 2 px wide.
    let (rx, ry) = at(2, 1);
    p.assert_area((rx, ry, 2, ch), ORANGE);
    assert_eq!(p.at(rx + 2, ry), pane);
    // A block cursor on a wide character covers both cells.
    let (ox, oy) = at(4, 1);
    p.assert_area((ox, oy, 2 * cw, ch), ORANGE);
    assert_eq!(p.at(ox + 2 * cw, oy), pane);
}

#[test]
fn other_cursor_styles() {
    let fonts = fonts();
    let size = (fonts.cell_width, fonts.cell_height);
    let (cw, ch) = (size.0 as i32, size.1 as i32);
    let mut target = Target::offscreen(gpu(), 8 * size.0 + 14, 2 * size.1 + 10);
    let mut renderer = Renderer::new(gpu(), target.format(), fonts.clone());
    let mut frame = Frame::new(WINDOW, 255);
    frame.grids.push(grid(1, size));
    let cursor = |x, style| FrameCursor { grid: 0, x, y: 0, style, color: ORANGE, text_color: BLACK, wide: false };
    frame.cursors =
        vec![cursor(0, CursorStyle::Underline), cursor(2, CursorStyle::Hollow), cursor(4, CursorStyle::Lock)];
    let viewport = (0, 0, target.size().0, target.size().1);
    renderer.draw(gpu(), &mut target, &mut frame, viewport, true);
    let p = Pixels::of(&target);
    let (ux, uy) = cell((5, 3), size, 0, 0);
    p.assert_area((ux, uy + ch - 2, cw, 2), ORANGE);
    assert_eq!(p.at(ux, uy + ch - 3), PANE);
    let (hx, hy) = cell((5, 3), size, 2, 0);
    for (x, y, w, h) in [(hx, hy, cw, 1), (hx, hy + ch - 1, cw, 1), (hx, hy, 1, ch), (hx + cw - 1, hy, 1, ch)] {
        p.assert_area((x, y, w, h), ORANGE);
    }
    p.assert_area((hx + 1, hy + 1, cw - 2, ch - 2), PANE);
    // The Nerd Font lock in the cursor color.
    let lock = fonts.rasterize('\u{F023}', face_for(false, false)).expect("the lock");
    assert!(p.assert_glyph(&fonts, lock, cell((5, 3), size, 4, 0), ORANGE, PANE) > 0);
}

#[test]
fn colored_glyphs_and_clusters_keep_their_bitmaps() {
    let fonts = fonts();
    let size = (fonts.cell_width, fonts.cell_height);
    let mut target = Target::offscreen(gpu(), 8 * size.0 + 14, 2 * size.1 + 10);
    let mut renderer = Renderer::new(gpu(), target.format(), fonts.clone());
    let mut frame = Frame::new(WINDOW, 255);
    let mut g = grid(1, size);
    let (cells, clusters) = g.row_and_clusters_mut(0);
    // A colored glyph does not take its cell's color.
    cells[0] = FrameCell { ch: 0x1F600, fg: GREEN, flags: WIDE, ..FrameCell::blank(RED) };
    cells[1].bg = RED;
    cells[4] = FrameCell { ch: 'e' as u32, fg: WHITE, flags: CLUSTER, ..FrameCell::blank(RED) };
    clusters.push((4, "e\u{301}".into()));
    frame.grids.push(g);
    let viewport = (0, 0, target.size().0, target.size().1);
    renderer.draw(gpu(), &mut target, &mut frame, viewport, true);
    let p = Pixels::of(&target);
    let emoji = fonts.rasterize('\u{1F600}', face_for(false, false)).expect("an emoji");
    if emoji.colored {
        // Checked within the first cell: the bitmap may reach into the second.
        assert!(p.assert_glyph(&fonts, emoji, cell((5, 3), size, 0, 0), GREEN, RED) > 0);
    } else {
        eprintln!("no color emoji font: the colored glyph is not checked");
    }
    let accented = fonts.rasterize_cluster("e\u{301}", face_for(false, false)).expect("a cluster");
    assert!(p.assert_glyph(&fonts, accented, cell((5, 3), size, 4, 0), WHITE, RED) > 0);
}

#[test]
fn two_renderers_keep_to_their_viewports() {
    let fonts = fonts();
    let size = (fonts.cell_width, fonts.cell_height);
    let (w, h) = (8 * size.0 + 14, 2 * size.1 + 10);
    let mut target = Target::offscreen(gpu(), 2 * w + 10, h);
    let mut left = Renderer::new(gpu(), target.format(), fonts.clone());
    let mut right = Renderer::new(gpu(), target.format(), fonts);

    let mut a = Frame::new(WINDOW, 255);
    a.grids.push(grid(1, size));
    a.grids[0].row_mut(0)[0] = FrameCell { ch: 'A' as u32, fg: WHITE, ..FrameCell::blank(RED) };
    left.draw(gpu(), &mut target, &mut a, (0, 0, w, h), true);
    // The right pane's grid, rects and viewport reach past their viewport:
    // into the left one, and past the target's right side.
    let mut b = Frame::new(BLUE, 255);
    let mut g = Grid::new(1, (-20, 0, w + 40, h), (13, 3), (8, 2), BLUE);
    g.row_mut(0)[0] = FrameCell { ch: 'B' as u32, fg: WHITE, ..FrameCell::blank(BLUE) };
    b.grids.push(g);
    b.rects.push(Rect { x: -30, y: 0, w: 40, h, color: GREEN });
    right.draw(gpu(), &mut target, &mut b, (w as i32, 0, w + 50, h), true);

    let p = Pixels::of(&target);
    // Nothing of the right pane in the left one.
    let mut again = Target::offscreen(gpu(), w, h);
    let mut alone = Renderer::new(gpu(), again.format(), left.fonts.clone());
    alone.draw(gpu(), &mut again, &mut a, (0, 0, w, h), true);
    let only = Pixels::of(&again);
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            assert_eq!(p.at(x, y), only.at(x, y), "({x}, {y})");
        }
    }
    // The right pane's rect from its viewport's left side, then its grid.
    p.assert_area((w as i32, 0, 10, h as i32), GREEN);
    assert_eq!(p.at(w as i32 + 10, 1), BLUE);
    let bitmap = left.fonts.rasterize('B', face_for(false, false)).expect("B");
    assert!(p.assert_glyph(&left.fonts, bitmap, (w as i32 + 13, 3), WHITE, BLUE) > 0);
    // The right viewport, cut at the target's right side, is filled to it.
    p.assert_area((2 * w as i32, 0, 10, h as i32), BLUE);
}

#[test]
fn a_viewport_drawn_without_clear_keeps_what_is_under_it() {
    let fonts = fonts();
    let size = (fonts.cell_width, fonts.cell_height);
    let (w, h) = (8 * size.0 + 14, 2 * size.1 + 10);
    let mut target = Target::offscreen(gpu(), w + 40, h);
    let mut pane = Renderer::new(gpu(), target.format(), fonts.clone());
    let mut ui = Renderer::new(gpu(), target.format(), fonts);
    let mut a = Frame::new(WINDOW, OPACITY);
    a.grids.push(grid(1, size));
    pane.draw(gpu(), &mut target, &mut a, (0, 0, w, h), true);
    let before = Pixels::of(&target);
    assert_eq!(before.at(0, 0), premultiply(WINDOW, OPACITY), "the viewport's fill");
    // Outside every viewport, a new target is transparent.
    before.assert_area((w as i32, 0, 40, h as i32), [0; 4]);

    // A UI layer over the whole window: a dimming veil over the pane, a
    // divider, and a cell of a grid without padding.
    let veil = [0, 0, 0, 102];
    let mut ui_frame = Frame::new(WINDOW, OPACITY);
    ui_frame.grids.push(Grid::new(7, (w as i32, 0, size.0, size.1), (w as i32, 0), (1, 1), RED));
    ui_frame.rects =
        vec![Rect { x: 0, y: 0, w, h, color: veil }, Rect { x: w as i32 + 35, y: 0, w: 2, h, color: WHITE }];
    ui.draw(gpu(), &mut target, &mut ui_frame, (0, 0, w + 40, h), false);
    let after = Pixels::of(&target);
    for (x, y) in [(0, 0), (2, 1), (5, 3), (w as i32 - 1, h as i32 - 1)] {
        after.assert_near(x, y, over(veil, before.at(x, y)));
    }
    after.assert_area((w as i32, 0, size.0 as i32, size.1 as i32), RED);
    after.assert_area((w as i32 + 35, 0, 2, h as i32), WHITE);
    after.assert_area((w as i32 + size.0 as i32, 0, 1, h as i32), [0; 4]);
}

#[test]
fn rects_cover_the_grids_glyphs_and_cursors() {
    let fonts = fonts();
    let size = (fonts.cell_width, fonts.cell_height);
    let (cw, ch) = (size.0 as i32, size.1 as i32);
    let mut target = Target::offscreen(gpu(), 8 * size.0 + 14, 2 * size.1 + 10);
    let mut renderer = Renderer::new(gpu(), target.format(), fonts);
    let mut frame = Frame::new(WINDOW, 255);
    let mut g = grid(1, size);
    g.row_mut(0)[0] = FrameCell { ch: 'M' as u32, fg: WHITE, ..FrameCell::blank(RED) };
    frame.grids.push(g);
    frame.cursors.push(FrameCursor {
        grid: 0,
        x: 1,
        y: 0,
        style: CursorStyle::Block,
        color: ORANGE,
        text_color: BLACK,
        wide: false,
    });
    let (x, y) = cell((5, 3), size, 0, 0);
    // An opaque rect over the glyph and the cursor, a translucent one over a
    // plain cell.
    frame.rects = vec![
        Rect { x, y, w: 2 * size.0, h: size.1, color: CYAN },
        Rect { x: x + 2 * cw, y, w: size.0, h: size.1, color: [255, 255, 255, 51] },
    ];
    let viewport = (0, 0, target.size().0, target.size().1);
    renderer.draw(gpu(), &mut target, &mut frame, viewport, true);
    let p = Pixels::of(&target);
    p.assert_area((x, y, 2 * cw, ch), CYAN);
    let light = over([51, 51, 51, 51], PANE);
    for (px, py) in [(x + 2 * cw, y), (x + 3 * cw - 1, y + ch - 1)] {
        p.assert_near(px, py, light);
    }
    assert_eq!(p.at(x + 3 * cw, y), PANE);
}

#[test]
fn only_dirty_rows_change_and_moved_grids_follow() {
    let fonts = fonts();
    let size = (fonts.cell_width, fonts.cell_height);
    let (w, h) = (8 * size.0 + 14, 2 * size.1 + 10);
    let mut renderer = Renderer::new(gpu(), Target::offscreen(gpu(), 1, 1).format(), fonts.clone());
    let mut frame = Frame::new(WINDOW, 255);
    let mut g = grid(1, size);
    g.row_mut(0)[0] = FrameCell { ch: 'M' as u32, fg: WHITE, ..FrameCell::blank(RED) };
    g.row_mut(1)[0] = FrameCell { ch: 'W' as u32, fg: WHITE, ..FrameCell::blank(RED) };
    frame.grids.push(g);
    let mut target = Target::offscreen(gpu(), w, h);
    renderer.draw(gpu(), &mut target, &mut frame, (0, 0, w, h), true);

    // Row 1 changes; row 0 is drawn from what the renderer kept.
    frame.grids[0].row_mut(1)[0] = FrameCell { ch: 'x' as u32, fg: WHITE, ..FrameCell::blank(BLUE) };
    let mut target = Target::offscreen(gpu(), w, h);
    renderer.draw(gpu(), &mut target, &mut frame, (0, 0, w, h), true);
    let p = Pixels::of(&target);
    let face = face_for(false, false);
    assert!(p.assert_glyph(&fonts, fonts.rasterize('M', face).unwrap(), cell((5, 3), size, 0, 0), WHITE, RED) > 0);
    assert!(p.assert_glyph(&fonts, fonts.rasterize('x', face).unwrap(), cell((5, 3), size, 0, 1), WHITE, BLUE) > 0);

    // The grid moves 4 px right and 1 down without a dirty row.
    let g = &mut frame.grids[0];
    (g.x, g.y) = (9, 4);
    let mut target = Target::offscreen(gpu(), w, h);
    renderer.draw(gpu(), &mut target, &mut frame, (0, 0, w, h), true);
    let p = Pixels::of(&target);
    assert!(p.assert_glyph(&fonts, fonts.rasterize('M', face).unwrap(), cell((9, 4), size, 0, 0), WHITE, RED) > 0);
}

#[test]
fn padding_extends_the_nearest_cells_where_asked() {
    let fonts = fonts();
    let size = (fonts.cell_width, fonts.cell_height);
    let (cw, ch) = (size.0 as i32, size.1 as i32);
    let mut renderer = Renderer::new(gpu(), Target::offscreen(gpu(), 1, 1).format(), fonts);
    let (w, h) = (8 * size.0 + 14, 2 * size.1 + 10);
    let (right, bottom) = (5 + 8 * cw, 3 + 2 * ch);
    for extend in
        [Extend { left: true, up: true, ..Extend::default() }, Extend { right: true, down: true, ..Extend::default() }]
    {
        let mut frame = Frame::new(WINDOW, 255);
        let mut g = grid(1, size);
        g.extend = extend;
        g.row_mut(0)[0].bg = RED;
        g.row_mut(1)[7].bg = BLUE;
        frame.grids.push(g);
        let mut target = Target::offscreen(gpu(), w, h);
        renderer.draw(gpu(), &mut target, &mut frame, (0, 0, w, h), true);
        let p = Pixels::of(&target);
        // The pane's corners and the padding beside the colored cells.
        let (top_left, bottom_right) = if extend.left { (RED, PANE) } else { (PANE, BLUE) };
        assert_eq!((p.at(2, 1), p.at(4, 3), p.at(5, 2)), (top_left, top_left, top_left), "{extend:?}");
        assert_eq!(
            (p.at(right + 4, bottom + 3), p.at(right, bottom - 1), p.at(right - 1, bottom)),
            (bottom_right, bottom_right, bottom_right),
            "{extend:?}"
        );
        // Beside other cells, the padding takes their backgrounds or the pane's.
        assert_eq!((p.at(4, 3 + ch), p.at(5 + cw, 2)), (PANE, PANE), "{extend:?}");
        assert_eq!((p.at(right, 3), p.at(5, bottom)), (PANE, PANE), "{extend:?}");
    }
}
