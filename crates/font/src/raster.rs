//! Drawing glyphs into bitmaps the way FreeType drew them for crossfont
//! with this system's fontconfig settings (hintslight, rgba=rgb,
//! lcdfilter=lcddefault): light hinting, coverage rendered at three times
//! the horizontal resolution through FreeType's default LCD filter, and the
//! three subpixels of each pixel averaged back into one coverage, as the
//! terminal used them.

use skrifa::font::glyph::bitmap::{Origin, Pixels};
use skrifa::font::glyph::outline::OutlineSource;
use skrifa::{DrawMemory, GlyphId, HintOptions, PathSink, RasterTarget, ScalerFont};
use zeno::{Command, Mask, Transform, Vector};

use crate::Bitmap;
use crate::catalog::Typeface;

/// FreeType's default LCD filter (FT_LCD_FILTER_DEFAULT): five taps over
/// subpixels, summing to 256.
const LCD_WEIGHTS: [u32; 5] = [0x08, 0x4D, 0x56, 0x4D, 0x08];

/// How far FreeType widens a glyph's box on each side for the filter's
/// reach, in 26.6 fixed point: two subpixels.
const LCD_PADDING: i32 = 43;

/// A font at one size.
pub(crate) struct Sized {
    /// Draws outlines at the size FreeType scaled them to: the requested
    /// size in 26.6 fixed point.
    scaler: ScalerFont,
    /// The em size requested, in pixels, which sizes bitmaps.
    px: f32,
}

impl Sized {
    pub fn new(typeface: &Typeface, px: f32) -> Sized {
        let font = typeface.font.clone();
        let ppem = (px * 64.0).round() / 64.0;
        // Ubuntu's Japanese support turns hinting off for its CJK fonts up
        // to 18 pixels, where hinting crowds their many strokes.
        if typeface.cjk && px <= 18.0 {
            return Sized { scaler: ScalerFont::unhinted(font, Some(ppem)), px };
        }
        // FreeType's light hinting runs its automatic hinter on TrueType
        // outlines and the font's own hints on PostScript ones, both moving
        // points only vertically.
        let postscript =
            matches!(font.outline_glyphs().underlying_source(), Some(OutlineSource::Cff | OutlineSource::Cff2));
        let engine = if postscript { HintOptions::interpreter() } else { HintOptions::auto() };
        Sized { scaler: ScalerFont::hinted(font, ppem, engine.with_target(RasterTarget::Light)), px }
    }

    /// The em size requested, in pixels.
    pub fn px(&self) -> f32 {
        self.px
    }

    /// The em size outlines are drawn at, in pixels.
    pub fn ppem(&self) -> f32 {
        self.scaler.ppem().unwrap_or(self.px)
    }

    /// The hinted advance of `glyph`, in pixels.
    pub fn advance(&self, glyph: GlyphId) -> Option<f32> {
        self.scaler.outline(glyph)?.draw(DrawMemory::Scratch, &mut Path::new()).ok()?.h_advance
    }

    pub fn draw(&self, glyph: GlyphId) -> Option<Bitmap> {
        match self.scaler.outline(glyph) {
            Some(outline) => {
                let mut path = Path::new();
                outline.draw(DrawMemory::Scratch, &mut path).ok()?;
                Some(path.coverage())
            }
            None => self.color_bitmap(glyph),
        }
    }

    /// A color bitmap glyph from the strike nearest the size, shrunk to the
    /// size the way crossfont shrinks it.
    fn color_bitmap(&self, glyph: GlyphId) -> Option<Bitmap> {
        let bitmap = self.scaler.font().bitmap_strikes().select_bitmap(glyph, Some(self.px))?;
        let (width, height, rgba) = match bitmap.pixels() {
            Pixels::Png(data) => decode_png(data)?,
            Pixels::Bgra(bgra) => (
                bgra.width(),
                bgra.height(),
                bgra.data().chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], p[3]]).collect(),
            ),
            // Monochrome strikes are not drawn; the fallback rule passes
            // over fonts that have nothing else.
            Pixels::Mask(_) => return None,
        };
        let top = match bitmap.origin() {
            Origin::TopLeft => bitmap.inner_y_bearing(),
            Origin::BottomLeft => bitmap.inner_y_bearing() + height as i32,
        };
        let glyph = Bitmap { width, height, left: bitmap.inner_x_bearing(), top, colored: true, rgba };
        // fontconfig's pixelsizefixupfactor: the size asked for over the strike's.
        let factor = f64::from(self.px) / f64::from(bitmap.ppem_y());
        Some(if factor < 1.0 { shrink(&glyph, factor) } else { glyph })
    }
}

/// An outline in pixels, y up, with its control box.
struct Path {
    commands: Vec<Command>,
    min: Vector,
    max: Vector,
}

impl Path {
    fn new() -> Path {
        Path { commands: Vec::new(), min: Vector::new(f32::MAX, f32::MAX), max: Vector::new(f32::MIN, f32::MIN) }
    }

    /// `(x, y)`, taken into the control box: FreeType sizes bitmaps by the
    /// box of all points, off-curve ones too.
    fn point(&mut self, x: f32, y: f32) -> Vector {
        self.min = Vector::new(self.min.x.min(x), self.min.y.min(y));
        self.max = Vector::new(self.max.x.max(x), self.max.y.max(y));
        Vector::new(x, y)
    }

    fn coverage(&self) -> Bitmap {
        if self.commands.is_empty() {
            return Bitmap::default();
        }
        let fixed = |v: f32| (v * 64.0).round() as i32;
        // The control box in whole pixels, widened by the filter's reach.
        let left = (fixed(self.min.x) - LCD_PADDING) >> 6;
        let right = (fixed(self.max.x) + LCD_PADDING + 63) >> 6;
        let bottom = fixed(self.min.y) >> 6;
        let top = (fixed(self.max.y) + 63) >> 6;
        let (width, height) = ((right - left) as usize, (top - bottom) as usize);
        let mut subpixels = vec![0u8; width * 3 * height];
        // Three subpixels per pixel, rows from the top.
        let to_bitmap = Transform { xx: 3.0, xy: 0.0, yx: 0.0, yy: -1.0, x: -3.0 * left as f32, y: top as f32 };
        Mask::new(&self.commands)
            .size(width as u32 * 3, height as u32)
            .transform(Some(to_bitmap))
            .render_into(&mut subpixels, None);
        let mut rgba = Vec::with_capacity(width * height * 4);
        for row in subpixels.chunks_exact(width * 3) {
            let filtered: Vec<u32> = (0..row.len())
                .map(|i| {
                    let taps = LCD_WEIGHTS.iter().enumerate();
                    let sum: u32 =
                        taps.filter_map(|(k, w)| Some(w * u32::from(*row.get((i + k).checked_sub(2)?)?))).sum();
                    (sum >> 8).min(255)
                })
                .collect();
            rgba.extend(filtered.chunks_exact(3).flat_map(|p| [255, 255, 255, ((p[0] + p[1] + p[2]) / 3) as u8]));
        }
        Bitmap { width: width as u32, height: height as u32, left, top, colored: false, rgba }
    }
}

impl PathSink for Path {
    fn move_to(&mut self, x: f32, y: f32) {
        let p = self.point(x, y);
        self.commands.push(Command::MoveTo(p));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.point(x, y);
        self.commands.push(Command::LineTo(p));
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let (c, p) = (self.point(cx0, cy0), self.point(x, y));
        self.commands.push(Command::QuadTo(c, p));
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        let (c0, c1, p) = (self.point(cx0, cy0), self.point(cx1, cy1), self.point(x, y));
        self.commands.push(Command::CurveTo(c0, c1, p));
    }

    fn close(&mut self) {
        self.commands.push(Command::Close);
    }
}

/// A PNG as premultiplied RGBA, premultiplied the way FreeType's PNG loader
/// does it.
fn decode_png(data: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
    decoder.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().ok()?;
    let mut pixels = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut pixels).ok()?;
    pixels.truncate(info.buffer_size());
    let mut rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => pixels,
        png::ColorType::GrayscaleAlpha => pixels.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        _ => return None,
    };
    for pixel in rgba.chunks_exact_mut(4) {
        let alpha = u32::from(pixel[3]);
        for channel in &mut pixel[..3] {
            let t = alpha * u32::from(*channel) + 0x80;
            *channel = ((t + (t >> 8)) >> 8) as u8;
        }
    }
    Some((info.width, info.height, rgba))
}

/// crossfont's `downsample_bitmap`: shrinks a color glyph by `factor`,
/// below 1, each target pixel the average of the source pixels it covers.
fn shrink(glyph: &Bitmap, factor: f64) -> Bitmap {
    let (width, height) = (glyph.width as usize, glyph.height as usize);
    let (target_width, target_height) = ((width as f64 * factor) as usize, (height as f64 * factor) as usize);
    let span = |i: usize| ((i as f64 / factor).round() as usize, ((i + 1) as f64 / factor).round() as usize);
    let mut rgba = Vec::with_capacity(target_width * target_height * 4);
    for (y0, y1) in (0..target_height).map(span) {
        for (x0, x1) in (0..target_width).map(span) {
            let mut sum = [0u32; 4];
            for y in y0..y1 {
                for x in x0..x1 {
                    let pixel = &glyph.rgba[(y * width + x) * 4..][..4];
                    sum.iter_mut().zip(pixel).for_each(|(s, &c)| *s += u32::from(c));
                }
            }
            let count = ((y1 - y0) * (x1 - x0)) as u32;
            rgba.extend(sum.map(|s| (s / count) as u8));
        }
    }
    Bitmap {
        width: target_width as u32,
        height: target_height as u32,
        left: (f64::from(glyph.left) * factor) as i32,
        top: (f64::from(glyph.top) * factor) as i32,
        colored: true,
        rgba,
    }
}

/// Draws `parts`, each a bitmap at an offset from the cluster's origin (y
/// up), over one another into one bitmap.
pub(crate) fn composite(parts: &[(i32, i32, Bitmap)]) -> Bitmap {
    let parts: Vec<_> = parts.iter().filter(|(_, _, b)| b.width > 0 && b.height > 0).collect();
    let Some(left) = parts.iter().map(|(x, _, b)| x + b.left).min() else { return Bitmap::default() };
    let right = parts.iter().map(|(x, _, b)| x + b.left + b.width as i32).max().unwrap_or(left);
    let top = parts.iter().map(|(_, y, b)| y + b.top).max().unwrap_or(0);
    let bottom = parts.iter().map(|(_, y, b)| y + b.top - b.height as i32).min().unwrap_or(top);
    let (width, height) = ((right - left) as usize, (top - bottom) as usize);
    let colored = parts.iter().any(|(_, _, b)| b.colored);
    let mut rgba = vec![0u8; width * height * 4];
    for (x, y, bitmap) in parts {
        let (dx, dy) = ((x + bitmap.left - left) as usize, (top - y - bitmap.top) as usize);
        for (row, source) in bitmap.rgba.chunks_exact(bitmap.width as usize * 4).enumerate() {
            let start = ((dy + row) * width + dx) * 4;
            for (target, pixel) in rgba[start..start + source.len()].chunks_exact_mut(4).zip(source.chunks_exact(4)) {
                // Premultiplied source over target; coverage glyphs are white.
                let pixel = if bitmap.colored { [pixel[0], pixel[1], pixel[2], pixel[3]] } else { [pixel[3]; 4] };
                let keep = 255 - u32::from(pixel[3]);
                for (t, s) in target.iter_mut().zip(pixel) {
                    *t = (u32::from(s) + u32::from(*t) * keep / 255) as u8;
                }
            }
        }
    }
    if !colored {
        rgba.chunks_exact_mut(4).for_each(|p| p[..3].fill(255));
    }
    Bitmap { width: width as u32, height: height as u32, left, top, colored, rgba }
}
