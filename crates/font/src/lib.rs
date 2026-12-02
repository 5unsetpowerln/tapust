//! The terminal's fonts without C libraries: fontdb finds them, skrifa reads
//! their outlines, metrics and bitmaps and hints the outlines, zeno turns
//! outlines into coverage, png decodes color emoji and harfrust shapes
//! grapheme clusters.
//!
//! Glyphs and metrics follow what crossfont, FreeType and fontconfig's
//! settings on the system this replaced produced: light hinting, LCD
//! filtered coverage and FreeType's rounding of the size metrics.

mod catalog;
mod metrics;
mod raster;

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Deref;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::thread::JoinHandle;

use skrifa::GlyphId;

use catalog::Typeface;
pub use catalog::{family_exists, warm_up};
use raster::Sized;

/// The family the terminal uses unless configured otherwise, bundled.
pub const DEFAULT_FAMILY: &str = "JetBrains Mono";

/// Index of a face of the terminal font: regular, bold, italic, bold italic.
pub type Face = usize;

pub fn face_for(bold: bool, italic: bool) -> Face {
    (bold as usize) | ((italic as usize) << 1)
}

/// A rasterized glyph in RGBA, ready for the atlas.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    /// Pixels from the cell origin to the bitmap's left edge.
    pub left: i32,
    /// Pixels from the baseline up to the bitmap's top edge.
    pub top: i32,
    /// Color glyphs (emoji) carry premultiplied RGBA; others carry coverage in alpha.
    pub colored: bool,
    pub rgba: Vec<u8>,
}

#[derive(Debug)]
pub enum Error {
    /// No bundled or installed font has this family name.
    NoFamily(String),
    /// The family's font files could not be read.
    Unreadable(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Error::NoFamily(family) => write!(f, "no font family is named {family:?}"),
            Error::Unreadable(family) => write!(f, "the fonts of the family {family:?} cannot be read"),
        }
    }
}

impl std::error::Error for Error {}

/// The terminal font at one size and scale. Clones share it, and loading
/// the same font while a pane holds it gives that one.
#[derive(Clone)]
pub struct Fonts(Rc<Loaded>);

pub struct Loaded {
    /// The configured family's faces, indexed by `Face`.
    faces: [Arc<Typeface>; 4],
    /// The em size in pixels, as crossfont computed it from points.
    px: f32,
    /// Typefaces at this size, by typeface id.
    sized: RefCell<HashMap<usize, Sized>>,
    pub cell_width: u32,
    pub cell_height: u32,
    /// Distance from the cell top to the baseline.
    pub baseline: i32,
    /// Underline top, relative to the cell top; the underline shapes keep
    /// it within a quarter cell below the cell.
    pub underline_y: i32,
    pub underline_thickness: i32,
    pub strike_y: i32,
}

impl Deref for Fonts {
    type Target = Loaded;

    fn deref(&self) -> &Loaded {
        &self.0
    }
}

type Key = (String, u32, u64);

type Loading = JoinHandle<Result<Loaded, Error>>;

thread_local! {
    static LOADED: RefCell<Vec<(Key, Weak<Loaded>)>> = const { RefCell::new(Vec::new()) };
    /// Fonts `preload` is loading, which `new` takes.
    static LOADING: RefCell<Vec<(Key, Loading)>> = const { RefCell::new(Vec::new()) };
}

impl Fonts {
    /// Starts loading a font on another thread, for the `new` that will ask
    /// for it, which then waits for it rather than loading it.
    pub fn preload(family: &str, points: f32, scale: f64) {
        let key = (family.to_owned(), points.to_bits(), scale.to_bits());
        let family = family.to_owned();
        let load = move || Loaded::new(&family, points, scale);
        if let Ok(loading) = std::thread::Builder::new().name("font-load".into()).spawn(load) {
            LOADING.with_borrow_mut(|l| l.push((key, loading)));
        }
    }

    pub fn new(family: &str, points: f32, scale: f64) -> Result<Fonts, Error> {
        let key = (family.to_owned(), points.to_bits(), scale.to_bits());
        let held = LOADED.with_borrow(|l| l.iter().find(|(k, _)| *k == key).and_then(|(_, w)| w.upgrade()));
        if let Some(loaded) = held {
            return Ok(Fonts(loaded));
        }
        let loading = LOADING.with_borrow_mut(|l| l.iter().position(|(k, _)| *k == key).map(|i| l.remove(i).1));
        let loaded = match loading {
            Some(loading) => loading.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))?,
            None => Loaded::new(family, points, scale)?,
        };
        let loaded = Rc::new(loaded);
        LOADED.with_borrow_mut(|l| {
            l.retain(|(_, w)| w.strong_count() > 0);
            l.push((key, Rc::downgrade(&loaded)));
        });
        Ok(Fonts(loaded))
    }
}

/// Pixels per em for `points` at `scale`, as crossfont computes them: the
/// points kept to millionths, at 96 dots per inch.
fn pixels(points: f32, scale: f64) -> f32 {
    let millionths = ((points * scale as f32).clamp(1.0, 3999.0) * 1_000_000.0) as u32;
    (f64::from(millionths) / 1_000_000.0) as f32 * 96.0 / 72.0
}

impl Loaded {
    fn new(family: &str, points: f32, scale: f64) -> Result<Loaded, Error> {
        let faces = catalog::family(family)?;
        let px = pixels(points, scale);
        let regular = Sized::new(&faces[0], px);
        let metrics = metrics::Metrics::new(&faces[0], &regular);
        let cell_width = metrics.average_advance.ceil().max(1.0) as u32;
        let cell_height = metrics.line_height.ceil().max(1.0) as u32;
        let baseline = (cell_height as f32 + metrics.descent).round() as i32;
        let underline_thickness = metrics.underline_thickness.round().max(1.0) as i32;
        let underline_y = baseline - metrics.underline_position.round() as i32 - underline_thickness / 2;
        let strike_y = baseline - metrics.strikeout_position.round() as i32;
        let sized = HashMap::from([(faces[0].id, regular)]);
        Ok(Loaded {
            faces,
            px,
            sized: RefCell::new(sized),
            cell_width,
            cell_height,
            baseline,
            underline_y,
            underline_thickness,
            strike_y,
        })
    }

    /// Rasterizes `ch` in `face`; a character missing from every font yields
    /// the configured font's .notdef glyph.
    pub fn rasterize(&self, ch: char, face: Face) -> Option<Bitmap> {
        let (typeface, glyph) = self.pick(ch, face, None);
        self.with_sized(&typeface, |sized| sized.draw(glyph))
    }

    /// Rasterizes a grapheme cluster of several codepoints in `face`: shaped
    /// in the font that draws its first character, so marks sit over their
    /// base and flags, emoji with modifiers and ZWJ sequences become their
    /// ligatures.
    pub fn rasterize_cluster(&self, text: &str, face: Face) -> Option<Bitmap> {
        let first = text.chars().next()?;
        // VS16 and VS15 ask for emoji and text presentation.
        let emoji = if text.contains('\u{FE0F}') {
            Some(true)
        } else if text.contains('\u{FE0E}') {
            Some(false)
        } else {
            None
        };
        let (typeface, _) = self.pick(first, face, emoji);
        let shaper = harfrust::ShaperFont::new(&typeface.font);
        let mut buffer = harfrust::Buffer::new();
        buffer.push_str(text);
        buffer.guess_segment_properties();
        harfrust::shape(&shaper, &mut buffer, harfrust::ShapeOptions::new()).ok()?;
        self.with_sized(&typeface, |sized| {
            // harfrust positions in font units.
            let scale = sized.ppem() / f32::from(typeface.font.units_per_em());
            let mut pen = 0;
            let mut parts = Vec::new();
            for (info, position) in buffer.glyph_infos().iter().zip(buffer.glyph_positions()) {
                let x = ((pen + position.x_offset) as f32 * scale).round() as i32;
                let y = (position.y_offset as f32 * scale).round() as i32;
                pen += position.x_advance;
                parts.push((x, y, sized.draw(GlyphId::new(info.glyph_id))?));
            }
            Some(raster::composite(&parts))
        })
    }

    /// The typeface that draws `ch` in `face` and its glyph: the configured
    /// family's, the bundled symbols' for a private-use character, a system
    /// font's, or the configured family's .notdef glyph. `emoji` asks for
    /// emoji or text presentation, in place of the character's own; asking
    /// for emoji puts color fonts before the configured family.
    fn pick(&self, ch: char, face: Face, emoji: Option<bool>) -> (Arc<Typeface>, GlyphId) {
        let found = |typeface: Arc<Typeface>| typeface.glyph(ch).map(|glyph| (typeface, glyph));
        let color = || catalog::fallback(ch, face, true).filter(|t| t.color).and_then(found);
        let own = || found(self.faces[face].clone());
        let symbols = || catalog::private_use(ch).then(catalog::symbols).and_then(found);
        let emoji_presentation = emoji.unwrap_or_else(|| catalog::emoji_presentation(ch));
        let system = || catalog::fallback(ch, face, emoji_presentation).and_then(found);
        (emoji == Some(true))
            .then(color)
            .flatten()
            .or_else(own)
            .or_else(symbols)
            .or_else(system)
            .unwrap_or_else(|| (self.faces[face].clone(), GlyphId::NOTDEF))
    }

    /// Runs `f` with `typeface` at this size.
    fn with_sized<R>(&self, typeface: &Typeface, f: impl FnOnce(&Sized) -> R) -> R {
        let mut sized = self.sized.borrow_mut();
        f(sized.entry(typeface.id).or_insert_with(|| Sized::new(typeface, self.px)))
    }
}

#[cfg(test)]
mod tests;
