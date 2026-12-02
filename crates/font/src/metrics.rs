//! A face's size metrics as FreeType reports them to crossfont, in FreeType's
//! fixed point and with its rounding, so cells keep the sizes they had.

use skrifa::font::metrics::LineBox;
use skrifa::raw::types::F48Dot16;

use crate::catalog::Typeface;
use crate::raster::Sized;

/// crossfont's `Metrics`, in pixels.
pub(crate) struct Metrics {
    pub average_advance: f64,
    pub line_height: f64,
    pub descent: f32,
    pub underline_position: f32,
    pub underline_thickness: f32,
    pub strikeout_position: f32,
}

/// FreeType's FT_MulFix: `a * b / 65536`, rounded half away from zero.
fn mul_fix(a: i64, b: i64) -> i64 {
    let product = a * b;
    ((product.abs() + 0x8000) >> 16) * product.signum()
}

/// FreeType's FT_DivFix: `a * 65536 / b`, rounded half away from zero.
fn div_fix(a: i64, b: i64) -> i64 {
    (((a.abs() << 16) + b.abs() / 2) / b.abs()) * (a.signum() * b.signum())
}

fn pix_floor(v: i64) -> i64 {
    v & !63
}

fn pix_ceil(v: i64) -> i64 {
    pix_floor(v + 63)
}

fn pix_round(v: i64) -> i64 {
    pix_floor(v + 32)
}

/// Font units as integers, as FreeType reads them.
fn units(value: F48Dot16) -> i64 {
    value.to_f64().round() as i64
}

impl Metrics {
    /// The metrics of `typeface` at the size `sized` draws it.
    pub fn new(typeface: &Typeface, sized: &Sized) -> Metrics {
        let font = &typeface.font;
        let global = font.metrics();
        let style = font.style_metrics();
        // crossfont asks for the size in 26.6; FreeType's size metrics keep
        // the scale unrounded, even for TrueType fonts that ask for whole
        // pixels.
        let scale = div_fix((sized.px() * 64.0).round() as i64, i64::from(global.units_per_em));
        let x_scale = scale as f32 / 65536.0;
        let scaled = |units: i64| units as f32 * x_scale / 64.0;

        // FreeType's face metrics are hhea's, or OS/2's when hhea has none.
        let nonzero = |line: &LineBox| units(line.ascender) != 0 || units(line.descender) != 0;
        let line = global
            .hhea_line
            .filter(nonzero)
            .or(global.typo_line.filter(nonzero))
            .or(global.win_line.map(|win| LineBox {
                ascender: win.ascender,
                descender: win.descender,
                ..Default::default()
            }))
            .unwrap_or_default();
        let (ascender, descender) = (mul_fix(units(line.ascender), scale), mul_fix(units(line.descender), scale));
        let (ascender, descender) = (pix_ceil(ascender), pix_floor(descender));
        let height = units(line.ascender) - units(line.descender) + units(line.line_gap);
        let height = pix_round(mul_fix(height, scale)) as f64 / 64.0;
        let (ascent, descent) = (ascender as f32 / 64.0, descender as f32 / 64.0);
        let line_height = height.max(f64::from(ascent - descent));

        // FreeType moves post's underline position from the top of the
        // stroke to its center.
        let (mut underline_position, mut underline_thickness) = match style.underline {
            Some(underline) => {
                let thickness = units(underline.thickness);
                (scaled(units(underline.position) - thickness / 2), scaled(thickness))
            }
            None => (0.0, 0.0),
        };
        if underline_position == 0.0 {
            underline_thickness = (descent.abs() / 5.0).round();
            underline_position = descent / 2.0;
        }
        let strikeout_position = match style.strike_through {
            Some(strike) => scaled(units(strike.position)),
            None => height as f32 / 2.0 + descent,
        };

        // The cell width is the hinted advance of '0'.
        let zero = typeface.glyph('0').and_then(|glyph| sized.advance(glyph));
        let max_advance = || pix_round(mul_fix(global.max_h_advance.map_or(0, units), scale)) as f32 / 64.0;
        Metrics {
            average_advance: f64::from(zero.unwrap_or_else(max_advance)),
            line_height,
            descent,
            underline_position,
            underline_thickness,
            strikeout_position,
        }
    }
}
