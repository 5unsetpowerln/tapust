//! The bundled family against what the terminal drew with crossfont and
//! FreeType before (reference.txt): the same cell metrics, and glyphs of the
//! same size and place whose coverage differs only by rasterizer rounding.

use font::{DEFAULT_FAMILY, Fonts};

/// The largest difference allowed in one pixel's coverage. The outlines and
/// their hinting are the same, so what is left is how zeno and FreeType's
/// rasterizer round partial coverage: at most 5 out of 255 over the
/// printable ASCII of all four faces at 16 and 32 pixels.
const PIXEL_TOLERANCE: u8 = 8;

/// The largest mean difference allowed over a glyph's pixels; the worst
/// glyph of the printable ASCII is under 1.
const MEAN_TOLERANCE: f64 = 1.0;

struct Glyph {
    points: f32,
    scale: f64,
    face: usize,
    ch: char,
    left: i32,
    top: i32,
    width: u32,
    height: u32,
    coverage: Vec<u8>,
}

/// Points, scale, and the cell width and height, baseline, underline
/// position and thickness and strikeout position.
type Metrics = (f32, f64, [i64; 6]);

fn reference() -> (Vec<Metrics>, Vec<Glyph>) {
    let (mut metrics, mut glyphs) = (Vec::new(), Vec::<Glyph>::new());
    for line in include_str!("reference.txt").lines().filter(|line| !line.starts_with('#')) {
        let fields: Vec<&str> = line.split(' ').collect();
        match fields[0] {
            "metrics" => {
                let values: Vec<i64> = fields[3..].iter().map(|v| v.parse().unwrap()).collect();
                metrics.push((fields[1].parse().unwrap(), fields[2].parse().unwrap(), values.try_into().unwrap()));
            }
            "glyph" => glyphs.push(Glyph {
                points: fields[1].parse().unwrap(),
                scale: fields[2].parse().unwrap(),
                face: fields[3].parse().unwrap(),
                ch: char::from_u32(u32::from_str_radix(fields[4], 16).unwrap()).unwrap(),
                left: fields[5].parse().unwrap(),
                top: fields[6].parse().unwrap(),
                width: fields[7].parse().unwrap(),
                height: fields[8].parse().unwrap(),
                coverage: Vec::new(),
            }),
            _ => {
                let row = (0..line.len()).step_by(2).map(|i| u8::from_str_radix(&line[i..i + 2], 16).unwrap());
                glyphs.last_mut().unwrap().coverage.extend(row);
            }
        }
    }
    (metrics, glyphs)
}

#[test]
fn metrics_match_crossfont() {
    for (points, scale, expected) in reference().0 {
        let fonts = Fonts::new(DEFAULT_FAMILY, points, scale).unwrap();
        let actual: [i64; 6] = [
            fonts.cell_width.into(),
            fonts.cell_height.into(),
            fonts.baseline.into(),
            fonts.underline_y.into(),
            fonts.underline_thickness.into(),
            fonts.strike_y.into(),
        ];
        assert_eq!(actual, expected, "{points}pt at {scale}");
    }
}

#[test]
fn glyphs_match_crossfont() {
    for expected in reference().1 {
        let fonts = Fonts::new(DEFAULT_FAMILY, expected.points, expected.scale).unwrap();
        let actual = fonts.rasterize(expected.ch, expected.face).unwrap();
        let what = format!("{:?} in face {} at {}pt x{}", expected.ch, expected.face, expected.points, expected.scale);
        assert!(!actual.colored, "{what}");
        assert_eq!(
            (actual.left, actual.top, actual.width, actual.height),
            (expected.left, expected.top, expected.width, expected.height),
            "{what}"
        );
        let differences: Vec<u8> = actual
            .rgba
            .chunks_exact(4)
            .zip(&expected.coverage)
            .map(|(pixel, &coverage)| pixel[3].abs_diff(coverage))
            .collect();
        let worst = differences.iter().copied().max().unwrap_or(0);
        let mean = differences.iter().map(|&d| f64::from(d)).sum::<f64>() / differences.len() as f64;
        assert!(worst <= PIXEL_TOLERANCE && mean <= MEAN_TOLERANCE, "{what}: worst pixel {worst}, mean {mean:.2}");
    }
}
