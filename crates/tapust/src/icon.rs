//! Profile icons: the pictures of the programs the profile list offers,
//! loaded at the size the list shows them, once.

use std::sync::Arc;

use render::frame::Pixels;

use crate::profiles::Profile;

/// The icon of `profile`, `size` pixels square: its icon file's, else its
/// program's; none where the system has no icons for programs.
pub fn of(profile: &Profile, size: u32) -> Option<Arc<Pixels>> {
    #[cfg(windows)]
    return windows::of(profile, size);
    #[cfg(not(windows))]
    {
        let _ = (profile, size);
        None
    }
}

/// `width` x `height` straight-alpha RGBA pixels, premultiplied and made
/// `size` pixels square: each pixel the average of those it covers, or the
/// nearest one when enlarging. None for an empty image.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn fit(width: u32, height: u32, rgba: &[u8], size: u32) -> Option<Pixels> {
    if width == 0 || height == 0 || size == 0 || rgba.len() != width as usize * height as usize * 4 {
        return None;
    }
    let mul = |v: u8, a: u32| (u32::from(v) * a + 127) / 255;
    let premultiplied: Vec<[u32; 4]> = rgba
        .chunks_exact(4)
        .map(|p| {
            let a = u32::from(p[3]);
            [mul(p[0], a), mul(p[1], a), mul(p[2], a), a]
        })
        .collect();
    // The source pixels target pixel `i` covers along a side `from` long.
    let span = |i: u32, from: u32| {
        let start = i * from / size;
        start..((i + 1) * from / size).max(start + 1)
    };
    let mut out = Vec::with_capacity(size as usize * size as usize * 4);
    for ty in 0..size {
        let rows = span(ty, height);
        for tx in 0..size {
            let (mut sum, mut count) = ([0u32; 4], 0);
            for y in rows.clone() {
                for x in span(tx, width) {
                    for (s, v) in sum.iter_mut().zip(premultiplied[(y * width + x) as usize]) {
                        *s += v;
                    }
                    count += 1;
                }
            }
            out.extend(sum.map(|s| ((s + count / 2) / count) as u8));
        }
    }
    Some(Pixels::new(size, size, out))
}

#[cfg(windows)]
mod windows {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use render::frame::Pixels;
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDIBits,
        GetObjectW, HBITMAP,
    };
    use windows_sys::Win32::UI::Shell::SHDefExtractIconW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};

    use crate::profiles::Profile;
    use crate::pty::Program;

    /// The icons loaded, by file and size; None for a file without one.
    type Loaded = HashMap<(PathBuf, u32), Option<Arc<Pixels>>>;

    thread_local! {
        static LOADED: RefCell<Loaded> = RefCell::default();
    }

    pub(super) fn of(profile: &Profile, size: u32) -> Option<Arc<Pixels>> {
        let file = profile.icon.clone().or_else(|| program_file(&profile.program))?;
        LOADED.with_borrow_mut(|loaded| {
            loaded.entry((file, size)).or_insert_with_key(|(file, size)| load(file, *size).map(Arc::new)).clone()
        })
    }

    /// The executable `program` starts: its first word, looked for on PATH
    /// when it names no directory.
    fn program_file(program: &Program) -> Option<PathBuf> {
        let first = match program {
            Program::Argv(argv) => PathBuf::from(argv.first()?),
            Program::ShellCommand(line) => {
                let line = line.trim_start();
                let word = match line.strip_prefix('"') {
                    Some(quoted) => quoted.split('"').next()?,
                    None => line.split_whitespace().next()?,
                };
                PathBuf::from(word)
            }
            Program::LoginShell => return None,
        };
        if first.is_absolute() { Some(first) } else { crate::profiles::search_path(&first.to_string_lossy()) }
    }

    /// The icon of `file` at `size`: a PNG's picture, or the first icon of an
    /// icon file, a program or a library.
    fn load(file: &Path, size: u32) -> Option<Pixels> {
        if file.extension().is_some_and(|e| e.eq_ignore_ascii_case("png")) {
            return png(file, size);
        }
        let path: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
        let mut icon: HICON = std::ptr::null_mut();
        // SAFETY: a NUL-terminated path and a place for the large icon only.
        let result = unsafe { SHDefExtractIconW(path.as_ptr(), 0, 0, &mut icon, std::ptr::null_mut(), size) };
        if result != 0 || icon.is_null() {
            return None;
        }
        let pixels = icon_pixels(icon);
        // SAFETY: the icon SHDefExtractIconW made, no longer used.
        unsafe { DestroyIcon(icon) };
        let (width, height, rgba) = pixels?;
        super::fit(width, height, &rgba, size)
    }

    /// An icon's straight-alpha RGBA pixels: its color bitmap with its own
    /// alpha, or with its mask's where it has none (an icon of the time
    /// before alpha).
    fn icon_pixels(icon: HICON) -> Option<(u32, u32, Vec<u8>)> {
        // SAFETY: ICONINFO is plain data that GetIconInfo fills.
        let mut info: ICONINFO = unsafe { std::mem::zeroed() };
        // SAFETY: a valid icon and a place for its information.
        if unsafe { GetIconInfo(icon, &mut info) } == 0 {
            return None;
        }
        let pixels = bgra(info.hbmColor).map(|(width, height, mut data)| {
            if data.chunks_exact(4).all(|p| p[3] == 0) {
                let mask = bgra(info.hbmMask).filter(|m| (m.0, m.1) == (width, height));
                for (i, p) in data.chunks_exact_mut(4).enumerate() {
                    // Black in the mask is drawn, white is transparent.
                    p[3] = if mask.as_ref().is_some_and(|m| m.2[i * 4] != 0) { 0 } else { 255 };
                }
            }
            for p in data.chunks_exact_mut(4) {
                p.swap(0, 2);
            }
            (width, height, data)
        });
        // SAFETY: the bitmaps GetIconInfo made for the caller, no longer used.
        unsafe {
            DeleteObject(info.hbmColor);
            DeleteObject(info.hbmMask);
        }
        pixels
    }

    /// A bitmap's pixels as 32-bit BGRA rows from the top.
    fn bgra(bitmap: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
        if bitmap.is_null() {
            return None;
        }
        // SAFETY: BITMAP and BITMAPINFO are plain data that the calls fill.
        let mut bm: BITMAP = unsafe { std::mem::zeroed() };
        // SAFETY: a bitmap and a BITMAP the size given.
        let got = unsafe { GetObjectW(bitmap, size_of::<BITMAP>() as i32, (&raw mut bm).cast()) };
        let (width, height) = (u32::try_from(bm.bmWidth).ok()?, u32::try_from(bm.bmHeight).ok()?);
        if got == 0 || width == 0 || height == 0 {
            return None;
        }
        let mut header: BITMAPINFO = unsafe { std::mem::zeroed() };
        header.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            // Negative: the rows from the top.
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..header.bmiHeader
        };
        let mut data = vec![0u8; width as usize * height as usize * 4];
        // SAFETY: a memory DC for GetDIBits, deleted after; the buffer holds
        // the rows the header asks for.
        let lines = unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            let lines = GetDIBits(dc, bitmap, 0, height, data.as_mut_ptr().cast(), &mut header, DIB_RGB_COLORS);
            DeleteDC(dc);
            lines
        };
        (lines == height as i32).then_some((width, height, data))
    }

    /// A PNG file's picture at `size`.
    fn png(file: &Path, size: u32) -> Option<Pixels> {
        let data = std::fs::read(file).ok()?;
        let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
        decoder.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
        let mut reader = decoder.read_info().ok()?;
        let mut pixels = vec![0; reader.output_buffer_size()?];
        let info = reader.next_frame(&mut pixels).ok()?;
        pixels.truncate(info.buffer_size());
        let rgba: Vec<u8> = match info.color_type {
            png::ColorType::Rgba => pixels,
            png::ColorType::GrayscaleAlpha => pixels.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
            _ => return None,
        };
        super::fit(info.width, info.height, &rgba, size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Shrinking averages the premultiplied pixels a target pixel covers;
    // enlarging repeats the nearest; transparent pixels give no color.
    #[test]
    fn images_fit_the_size_premultiplied() {
        let red = [255, 0, 0, 255];
        let clear = [0, 255, 0, 0];
        let half_blue = [0, 0, 255, 128];
        let image = [red, clear, red, clear].concat();
        let shrunk = fit(2, 2, &image, 1).expect("an image");
        assert_eq!((shrunk.width, shrunk.height, shrunk.rgba.as_slice()), (1, 1, &[128, 0, 0, 128][..]));
        let grown = fit(1, 1, &half_blue, 2).expect("an image");
        assert_eq!(grown.rgba, [[0, 0, 128, 128]; 4].concat());
        assert_eq!(fit(0, 0, &[], 4), None);
        assert_eq!(fit(2, 2, &red, 4), None, "too few pixels");
    }
}
