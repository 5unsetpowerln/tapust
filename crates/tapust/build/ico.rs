//! tapust's Windows icon, drawn at build time from assets/tapust.svg: the
//! squares (`<rect>`s) of its pixel art, painted and made into the PNG
//! images of the sizes Windows shows icons at, in one ICO file. The build
//! scripts of tapust and of its installer share it.

use std::path::Path;

/// The sizes Windows asks an icon for (16 for lists and the title bar up
/// to 256 for large views), at every display scale.
const SIZES: [u32; 8] = [16, 20, 24, 32, 40, 48, 64, 256];

/// Writes the ICO of the SVG `svg` to `ico`.
pub fn write(svg: &Path, ico: &Path) {
    let text = std::fs::read_to_string(svg).unwrap_or_else(|err| panic!("cannot read {}: {err}", svg.display()));
    let (side, rects) = parse(&text).unwrap_or_else(|err| panic!("{}: {err}", svg.display()));
    let canvas = paint(side, &rects);
    let images: Vec<(u32, Vec<u8>)> = SIZES.iter().map(|&size| (size, png(size, &shrink(&canvas, side, size)))).collect();
    std::fs::write(ico, icon_file(&images)).unwrap_or_else(|err| panic!("cannot write {}: {err}", ico.display()));
}

/// A filled square of the drawing: x, y, width, height and RGB.
type Rect = (u32, u32, u32, u32, [u8; 3]);

/// The side of the SVG's square viewBox and its rectangles. Only what a
/// pixel-art editor writes is drawn: rectangles in `#rrggbb` on a
/// transparent square; anything else that draws is an error.
fn parse(text: &str) -> Result<(u32, Vec<Rect>), String> {
    let mut side = None;
    let mut rects = Vec::new();
    for tag in text.split('<').skip(1) {
        let tag = tag.split('>').next().unwrap_or_default();
        let name = tag.split_whitespace().next().unwrap_or_default();
        let attr = |key: &str| -> Option<&str> {
            let at = tag.find(&format!(" {key}=\""))? + key.len() + 3;
            tag[at..].split('"').next()
        };
        let number = |key: &str| -> Result<u32, String> {
            attr(key).and_then(|v| v.parse().ok()).ok_or_else(|| format!("a <{name}> has no whole number {key}"))
        };
        match name {
            "svg" => {
                let view: Vec<u32> =
                    attr("viewBox").unwrap_or_default().split_whitespace().filter_map(|v| v.parse().ok()).collect();
                match view[..] {
                    [0, 0, w, h] if w == h && w > 0 => side = Some(w),
                    _ => return Err("the viewBox must be a square from 0 0 in whole numbers".to_owned()),
                }
            }
            "rect" => {
                let fill = attr("fill").and_then(|f| f.strip_prefix('#')).filter(|f| f.len() == 6);
                let channel = |i: usize| fill.and_then(|f| u8::from_str_radix(&f[i..i + 2], 16).ok());
                let (Some(r), Some(g), Some(b)) = (channel(0), channel(2), channel(4)) else {
                    return Err("a <rect> has no fill of the form #rrggbb".to_owned());
                };
                rects.push((number("x")?, number("y")?, number("width")?, number("height")?, [r, g, b]));
            }
            "title" | "/title" | "/svg" | "?xml" | "!--" => {}
            _ if name.starts_with('/') || name.starts_with('!') => {}
            other => return Err(format!("<{other}> is not drawn: only <rect>s are")),
        }
    }
    let side = side.ok_or("there is no <svg> with a viewBox")?;
    Ok((side, rects))
}

/// The rectangles painted on a transparent `side` x `side` square, as
/// RGBA.
fn paint(side: u32, rects: &[Rect]) -> Vec<[u8; 4]> {
    let mut canvas = vec![[0; 4]; side as usize * side as usize];
    for &(x, y, w, h, [r, g, b]) in rects {
        for py in y.min(side)..(y + h).min(side) {
            for px in x.min(side)..(x + w).min(side) {
                canvas[(py * side + px) as usize] = [r, g, b, 255];
            }
        }
    }
    canvas
}

/// The canvas `size` pixels square: each pixel the average of those it
/// covers, weighed by their alpha, as straight-alpha RGBA bytes.
fn shrink(canvas: &[[u8; 4]], side: u32, size: u32) -> Vec<u8> {
    let span = |i: u32| (i * side / size)..((i + 1) * side / size).max(i * side / size + 1);
    let mut out = Vec::with_capacity(size as usize * size as usize * 4);
    for ty in 0..size {
        for tx in 0..size {
            let (mut sum, mut count) = ([0u64; 4], 0u64);
            for y in span(ty) {
                for x in span(tx) {
                    let [r, g, b, a] = canvas[(y * side + x) as usize].map(u64::from);
                    sum = [sum[0] + r * a, sum[1] + g * a, sum[2] + b * a, sum[3] + a];
                    count += 1;
                }
            }
            let color = |c: u64| (c + sum[3] / 2).checked_div(sum[3]).unwrap_or(0) as u8;
            out.extend([color(sum[0]), color(sum[1]), color(sum[2]), ((sum[3] + count / 2) / count) as u8]);
        }
    }
    out
}

/// A `size` x `size` RGBA image as PNG.
fn png(size: u32, rgba: &[u8]) -> Vec<u8> {
    let mut data = Vec::new();
    let mut encoder = png::Encoder::new(&mut data, size, size);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().expect("a PNG header");
    writer.write_image_data(rgba).expect("the PNG's pixels");
    writer.finish().expect("the PNG");
    data
}

/// An ICO file of PNG images: the header, an entry for each image, then
/// the images.
fn icon_file(images: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend(0u16.to_le_bytes());
    // 1: icons, not cursors.
    out.extend(1u16.to_le_bytes());
    out.extend((images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len() as u32;
    for (size, png) in images {
        // 0 stands for 256.
        let side = if *size >= 256 { 0 } else { *size as u8 };
        out.extend([side, side, 0, 0]);
        // One plane of 32 bits per pixel.
        out.extend(1u16.to_le_bytes());
        out.extend(32u16.to_le_bytes());
        out.extend((png.len() as u32).to_le_bytes());
        out.extend(offset.to_le_bytes());
        offset += png.len() as u32;
    }
    for (_, png) in images {
        out.extend(png);
    }
    out
}
