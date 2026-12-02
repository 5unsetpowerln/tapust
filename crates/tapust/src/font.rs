//! Font loading and rasterization (FreeType and fontconfig through crossfont).

use std::cell::RefCell;
#[cfg(unix)]
use std::ffi::CString;
use std::io;
#[cfg(unix)]
use std::io::Write;
use std::ops::Deref;
#[cfg(unix)]
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
use std::rc::{Rc, Weak};
use std::thread::JoinHandle;

use crossfont::{
    BitmapBuffer, FontDesc, FontKey, GlyphKey, Rasterize, RasterizedGlyph, Rasterizer, Size, Slant,
    Style, Weight,
};

/// ghostty's default fonts, bundled: JetBrains Mono 2.304 (OFL) and Symbols
/// Nerd Font 3.4.0 (MIT).
const EMBEDDED: [(&str, &[u8]); 5] = [
    ("JetBrainsMono-Regular", include_bytes!("../fonts/JetBrainsMono-Regular.ttf")),
    ("JetBrainsMono-Bold", include_bytes!("../fonts/JetBrainsMono-Bold.ttf")),
    ("JetBrainsMono-Italic", include_bytes!("../fonts/JetBrainsMono-Italic.ttf")),
    ("JetBrainsMono-BoldItalic", include_bytes!("../fonts/JetBrainsMono-BoldItalic.ttf")),
    ("SymbolsNerdFont-Regular", include_bytes!("../fonts/SymbolsNerdFont-Regular.ttf")),
];

#[cfg(unix)]
#[link(name = "fontconfig")]
unsafe extern "C" {
    fn FcConfigAppFontAddFile(config: *mut libc::c_void, file: *const libc::c_uchar) -> libc::c_int;
    fn FcPatternCreate() -> *mut libc::c_void;
    fn FcPatternDestroy(pattern: *mut libc::c_void);
    fn FcPatternAddString(
        pattern: *mut libc::c_void,
        object: *const libc::c_char,
        s: *const libc::c_uchar,
    ) -> libc::c_int;
    fn FcPatternGetString(
        pattern: *const libc::c_void,
        object: *const libc::c_char,
        n: libc::c_int,
        s: *mut *const libc::c_uchar,
    ) -> libc::c_int;
    fn FcConfigSubstitute(config: *mut libc::c_void, pattern: *mut libc::c_void, kind: libc::c_int) -> libc::c_int;
    fn FcDefaultSubstitute(pattern: *mut libc::c_void);
    fn FcFontMatch(
        config: *mut libc::c_void,
        pattern: *mut libc::c_void,
        result: *mut libc::c_int,
    ) -> *mut libc::c_void;
}

/// The families of `pattern`, in order.
#[cfg(unix)]
unsafe fn families(pattern: *const libc::c_void) -> Vec<String> {
    let mut families = Vec::new();
    let mut s: *const libc::c_uchar = std::ptr::null();
    // FcResultMatch is 0.
    while unsafe { FcPatternGetString(pattern, c"family".as_ptr(), families.len() as libc::c_int, &mut s) } == 0 {
        families.push(unsafe { std::ffi::CStr::from_ptr(s.cast()) }.to_string_lossy().into_owned());
    }
    families
}

/// Whether fontconfig has a font of the family `name`, or `name` is one of
/// its aliases (`monospace`). crossfont takes fontconfig's best match for any
/// name, which for a family that is not there is some other font: the
/// match must be `name` or a family fontconfig put before it in its place.
#[cfg(unix)]
pub fn family_exists(name: &str) -> bool {
    let Ok(family) = CString::new(name) else { return false };
    unsafe {
        let pattern = FcPatternCreate();
        FcPatternAddString(pattern, c"family".as_ptr(), family.as_ptr().cast());
        // FcMatchPattern is 0.
        FcConfigSubstitute(std::ptr::null_mut(), pattern, 0);
        FcDefaultSubstitute(pattern);
        let wanted = families(pattern);
        let mut result = 0;
        let matched = FcFontMatch(std::ptr::null_mut(), pattern, &mut result);
        FcPatternDestroy(pattern);
        if matched.is_null() {
            return false;
        }
        let found = families(matched);
        FcPatternDestroy(matched);
        let Some(at) = wanted.iter().position(|f| f.eq_ignore_ascii_case(name)) else { return false };
        found.iter().any(|f| wanted[..=at].iter().any(|w| w.eq_ignore_ascii_case(f)))
    }
}

/// Makes the bundled fonts visible to fontconfig, and so to crossfont,
/// without writing them to disk: each font lives in a memfd that stays open
/// for the life of the process and is added as an application font through
/// its `/proc/self/fd` path.
#[cfg(unix)]
pub fn register_embedded_fonts() -> io::Result<()> {
    for (name, data) in EMBEDDED {
        let name = CString::new(name).expect("font name");
        let fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
        if fd == -1 {
            return Err(io::Error::last_os_error());
        }
        let mut file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
        file.write_all(data)?;
        let path = CString::new(format!("/proc/self/fd/{fd}")).expect("path");
        if unsafe { FcConfigAppFontAddFile(std::ptr::null_mut(), path.as_ptr().cast()) } == 0 {
            return Err(io::Error::other(format!("fontconfig rejected the bundled font {name:?}")));
        }
        // fontconfig and FreeType open the font by this path later; keep it open.
        let _ = file.into_raw_fd();
    }
    Ok(())
}

/// Has Pango lay out the window's text with fontconfig, as on Linux:
/// Pango's Windows font map draws a character that none of the named fonts
/// has as a box, where fontconfig falls back to a font that has it, so the
/// same settings pick the same fonts. The bundled etc/fonts reads the
/// system's and the user's fonts. The default font map is the thread's, so
/// this runs on the thread that runs GTK, before it lays out any text and
/// after the bundled fonts are installed, as fontconfig reads them once.
#[cfg(windows)]
pub fn lay_out_with_fontconfig() {
    use gtk::prelude::Cast;
    let map = pangocairo::FontMap::for_font_type(pangocairo::cairo::FontType::FontTypeFt)
        .expect("Pango's fontconfig font map")
        .downcast::<pangocairo::FontMap>()
        .expect("a Cairo font map");
    pangocairo::FontMap::set_default(Some(&map));
}

/// Whether DirectWrite has a font of the family `name`: crossfont's
/// DirectWrite rasterizer finds a family by its exact name.
#[cfg(windows)]
pub fn family_exists(name: &str) -> bool {
    let Ok(mut rasterizer) = Rasterizer::new() else { return false };
    let desc = FontDesc::new(name, Style::Description { slant: Slant::Normal, weight: Weight::Normal });
    rasterizer.load_font(&desc, Size::new(crate::theme::FONT_POINTS)).is_ok()
}

/// Installs the bundled fonts for this user, as Windows (10 1809 and later)
/// installs fonts without administrator rights: the files under
/// %LOCALAPPDATA%\Microsoft\Windows\Fonts and their entries under the
/// user's Fonts registry key. crossfont's DirectWrite rasterizer reads only
/// installed fonts, and the bundled JetBrains Mono is the default font as
/// on Unix, so that the same configuration looks the same. A file's name
/// carries its size, so that a newer font goes beside one a running tapust
/// still has open.
#[cfg(windows)]
pub fn register_embedded_fonts() -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::Graphics::Gdi::AddFontResourceW;
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};

    let wide = |s: &std::ffi::OsStr| s.encode_wide().chain([0]).collect::<Vec<u16>>();
    let local = std::env::var_os("LOCALAPPDATA").ok_or_else(|| io::Error::other("LOCALAPPDATA is not set"))?;
    let dir = std::path::Path::new(&local).join(r"Microsoft\Windows\Fonts");
    std::fs::create_dir_all(&dir)?;
    let key = wide(r"Software\Microsoft\Windows NT\CurrentVersion\Fonts".as_ref());
    for (name, data) in EMBEDDED {
        let path = dir.join(format!("tapust-{name}-{}.ttf", data.len()));
        if std::fs::metadata(&path).map(|m| m.len()).ok() != Some(data.len() as u64) {
            std::fs::write(&path, data)?;
        }
        let value = wide(format!("{name} (TrueType)").as_ref());
        let file = wide(path.as_os_str());
        // SAFETY: NUL-terminated names; the data is the path in UTF-16 with
        // its NUL, `file.len() * 2` bytes.
        let status = unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr(), REG_SZ, file.as_ptr().cast(), (file.len() * 2) as u32)
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        // GDI and Pango have it in this session at once.
        // SAFETY: a NUL-terminated path.
        unsafe { AddFontResourceW(file.as_ptr()) };
    }
    // DirectWrite's system collection, which crossfont takes as it loads the
    // first font, now has them.
    let _ = dwrote::FontCollection::get_system(true);
    Ok(())
}

/// The terminal font when the configuration names none: the bundled
/// JetBrains Mono, as ghostty's default, on every system.
pub fn default_family() -> &'static str {
    crate::theme::FONT_FAMILY
}

/// The bundled symbols (Nerd Fonts'), for the private use characters the
/// terminal font lacks, before the system's fallback.
const SYMBOLS_FAMILY: &str = "Symbols Nerd Font";

/// Index of a face of the terminal font: regular, bold, italic, bold italic.
pub type Face = usize;

pub fn face_for(bold: bool, italic: bool) -> Face {
    (bold as usize) | ((italic as usize) << 1)
}

/// A rasterized glyph in RGBA, ready for the atlas.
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

/// The terminal font at one size and scale. Clones share it, and loading
/// the same font while a pane holds it gives that one: loading takes several
/// milliseconds (fontconfig and FreeType), which every new or moved pane paid.
#[derive(Clone)]
pub struct Fonts(Rc<Loaded>);

pub struct Loaded {
    rasterizer: RefCell<Rasterizer>,
    /// The terminal font, then the families for what it lacks, in order.
    families: Vec<String>,
    /// The em size in pixels, as crossfont sets it in FreeType.
    pixels: f64,
    /// The faces of each of `families`.
    faces: Vec<[FontKey; 4]>,
    /// The bundled symbols.
    symbols: Option<FontKey>,
    size: Size,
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

type Key = (Vec<String>, u32, u64);

fn key(families: &[&str], points: f32, scale: f64) -> Key {
    (families.iter().map(|family| (*family).to_owned()).collect(), points.to_bits(), scale.to_bits())
}

type Loading = JoinHandle<Result<Loaded, crossfont::Error>>;

thread_local! {
    static LOADED: RefCell<Vec<(Key, Weak<Loaded>)>> = const { RefCell::new(Vec::new()) };
    /// Fonts `preload` is loading, which `new` takes.
    static LOADING: RefCell<Vec<(Key, Loading)>> = const { RefCell::new(Vec::new()) };
}

impl Fonts {
    /// Starts loading a font on another thread, for the `new` that will ask
    /// for it, which then waits for it rather than loading it.
    #[cfg(unix)]
    pub fn preload(families: &[&str], points: f32, scale: f64) {
        let key = key(families, points, scale);
        let families = key.0.clone();
        let load = move || Loaded::new(families, points, scale);
        if let Ok(loading) = std::thread::Builder::new().name("font-load".into()).spawn(load) {
            LOADING.with_borrow_mut(|l| l.push((key, loading)));
        }
    }

    /// DirectWrite's objects stay on the thread that made them, so `new`
    /// loads the font where it is asked for.
    #[cfg(windows)]
    pub fn preload(_: &[&str], _: f32, _: f64) {}

    /// The fonts of `families`: the terminal font, then those for the
    /// characters it lacks.
    pub fn new(families: &[&str], points: f32, scale: f64) -> Result<Fonts, crossfont::Error> {
        let key = key(families, points, scale);
        let held = LOADED.with_borrow(|l| l.iter().find(|(k, _)| *k == key).and_then(|(_, w)| w.upgrade()));
        if let Some(loaded) = held {
            return Ok(Fonts(loaded));
        }
        let loading = LOADING.with_borrow_mut(|l| l.iter().position(|(k, _)| *k == key).map(|i| l.remove(i).1));
        let loaded = match loading {
            Some(loading) => loading.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))?,
            None => Loaded::new(key.0.clone(), points, scale)?,
        };
        let loaded = Rc::new(loaded);
        LOADED.with_borrow_mut(|l| {
            l.retain(|(_, w)| w.strong_count() > 0);
            l.push((key, Rc::downgrade(&loaded)));
        });
        Ok(Fonts(loaded))
    }
}

impl Loaded {
    fn new(families: Vec<String>, points: f32, scale: f64) -> Result<Loaded, crossfont::Error> {
        let mut rasterizer = Rasterizer::new()?;
        let size = Size::new(points * scale as f32);
        let faces = families.iter().map(|family| load_faces(&mut rasterizer, family, size)).collect::<Result<Vec<_>, _>>()?;
        let regular = faces[0][0];

        // FreeType needs one glyph loaded before the face's metrics are available.
        rasterizer.get_glyph(GlyphKey { font_key: regular, character: 'm', size })?;
        let metrics = rasterizer.metrics(regular, size)?;
        let cell_width = metrics.average_advance.ceil().max(1.0) as u32;
        let cell_height = metrics.line_height.ceil().max(1.0) as u32;
        let baseline = (cell_height as f32 + metrics.descent).round() as i32;
        let underline_thickness = metrics.underline_thickness.round().max(1.0) as i32;
        let underline_y = baseline - metrics.underline_position.round() as i32 - underline_thickness / 2;
        let strike_y = baseline - metrics.strikeout_position.round() as i32;
        let symbols = rasterizer
            .load_font(&FontDesc::new(SYMBOLS_FAMILY, Style::Description { slant: Slant::Normal, weight: Weight::Normal }), size)
            .ok();
        Ok(Loaded {
            rasterizer: RefCell::new(rasterizer),
            families,
            pixels: f64::from(size.as_px()),
            faces,
            symbols,
            size,
            cell_width,
            cell_height,
            baseline,
            underline_y,
            underline_thickness,
            strike_y,
        })
    }

    /// Rasterizes `ch` in `face`; a character missing from every font yields
    /// the replacement glyph.
    pub fn rasterize(&self, ch: char, face: Face) -> Option<Bitmap> {
        let font_key = self.font_for(ch, face);
        let found = self.rasterizer.borrow_mut().get_glyph(GlyphKey { font_key, character: ch, size: self.size });
        let glyph = match found {
            Ok(glyph) => glyph,
            Err(crossfont::Error::MissingGlyph(missing)) => self.symbol(ch).unwrap_or(missing),
            Err(_) => return None,
        };
        Some(to_bitmap(glyph))
    }

    /// `ch` from the bundled symbols, which DirectWrite's fallback does not
    /// reach.
    fn symbol(&self, ch: char) -> Option<RasterizedGlyph> {
        let key = GlyphKey { font_key: self.symbols?, character: ch, size: self.size };
        self.rasterizer.borrow_mut().get_glyph(key).ok()
    }

    /// The font for `ch` in `face`: the first of `families` that has it, the
    /// bundled symbols for a private use character none has, and otherwise
    /// the terminal font, whose system fallback takes it.
    fn font_for(&self, ch: char, face: Face) -> FontKey {
        let private = private_use(ch);
        if self.faces.len() == 1 && !private {
            return self.faces[0][face];
        }
        if let Some(family) = (0..self.families.len()).find(|&family| self.has_char(family, ch)) {
            return self.faces[family][face];
        }
        match self.symbols {
            Some(symbols) if private => symbols,
            _ => self.faces[0][face],
        }
    }

    /// Whether the family `families[family]` itself, not a fallback, has
    /// `ch`: crossfont tells only whether some font has it. Pango's fonts
    /// stay on the thread that loads them, so this asks on the thread drawing.
    fn has_char(&self, family: usize, ch: char) -> bool {
        use pangocairo::pango::prelude::{FontExt, FontMapExt};
        let map = pangocairo::FontMap::default();
        let mut desc = pangocairo::pango::FontDescription::new();
        desc.set_family(&self.families[family]);
        map.load_font(&map.create_context(), &desc).is_some_and(|font| font.has_char(ch))
    }

    /// `face` of the terminal font for Pango, with the configured families
    /// as its fallbacks.
    fn description(&self, face: Face) -> pangocairo::pango::FontDescription {
        use pangocairo::pango;
        let mut desc = pango::FontDescription::new();
        desc.set_family(&self.families.join(","));
        desc.set_absolute_size(self.pixels * f64::from(pango::SCALE));
        if face & 1 != 0 {
            desc.set_weight(pango::Weight::Bold);
        }
        if face & 2 != 0 {
            desc.set_style(pango::Style::Italic);
        }
        desc
    }
}

/// The four faces of `family` (see `face_for`); a missing bold or italic
/// face uses the regular one, like other terminals.
fn load_faces(rasterizer: &mut Rasterizer, family: &str, size: Size) -> Result<[FontKey; 4], crossfont::Error> {
    let desc = |slant, weight| FontDesc::new(family, Style::Description { slant, weight });
    let regular = rasterizer.load_font(&desc(Slant::Normal, Weight::Normal), size)?;
    let mut load = |slant, weight| rasterizer.load_font(&desc(slant, weight), size).unwrap_or(regular);
    Ok([regular, load(Slant::Normal, Weight::Bold), load(Slant::Italic, Weight::Normal), load(Slant::Italic, Weight::Bold)])
}

/// A private use character means what a font's convention says, which for
/// the terminal is Nerd Fonts': another font of the system's (FontAwesome,
/// Segoe's icons) may draw something else at it.
fn private_use(ch: char) -> bool {
    matches!(ch, '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..='\u{FFFFD}' | '\u{100000}'..='\u{10FFFD}')
}

impl Loaded {
    /// Rasterizes a grapheme cluster of several codepoints in `face` with
    /// Pango, which shapes it with fontconfig's fallback fonts: combining
    /// marks over their base, flags, emoji with modifiers, ZWJ sequences.
    pub fn rasterize_cluster(&self, text: &str, face: Face) -> Option<Bitmap> {
        use pangocairo::{cairo, pango};
        use pango::prelude::FontMapExt;
        let context = pangocairo::FontMap::default().create_context();
        let layout = pango::Layout::new(&context);
        layout.set_font_description(Some(&self.description(face)));
        layout.set_text(text);
        let (ink, _) = layout.pixel_extents();
        if ink.width() <= 0 || ink.height() <= 0 {
            return Some(Bitmap { width: 0, height: 0, left: 0, top: 0, colored: false, rgba: Vec::new() });
        }
        let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, ink.width(), ink.height()).ok()?;
        {
            let cr = cairo::Context::new(&surface).ok()?;
            // Red text: its pixels have no green or blue, while a color
            // glyph's have, even a gray one's (Noto's families).
            cr.set_source_rgb(1.0, 0.0, 0.0);
            cr.move_to(-f64::from(ink.x()), -f64::from(ink.y()));
            pangocairo::functions::show_layout(&cr, &layout);
        }
        surface.flush();
        let (width, height, stride) = (ink.width() as usize, ink.height() as usize, surface.stride() as usize);
        let data = surface.data().ok()?;
        let mut rgba = Vec::with_capacity(width * height * 4);
        let mut colored = false;
        for row in data.chunks(stride).take(height) {
            for px in row[..width * 4].chunks_exact(4) {
                // Cairo's ARGB32 is a native-endian u32: B, G, R, A in memory here.
                let [b, g, r, a] = [px[0], px[1], px[2], px[3]];
                colored |= g != 0 || b != 0;
                rgba.extend_from_slice(&[r, g, b, a]);
            }
        }
        if !colored {
            for px in rgba.chunks_exact_mut(4) {
                px[..3].fill(255);
            }
        }
        let baseline = layout.baseline() / pango::SCALE;
        Some(Bitmap { width: width as u32, height: height as u32, left: ink.x(), top: baseline - ink.y(), colored, rgba })
    }
}

fn to_bitmap(glyph: RasterizedGlyph) -> Bitmap {
    let (width, height) = (glyph.width.max(0) as u32, glyph.height.max(0) as u32);
    let (colored, rgba) = match glyph.buffer {
        // Grayscale or subpixel coverage: keep one coverage value in alpha.
        BitmapBuffer::Rgb(rgb) => (
            false,
            rgb.chunks_exact(3)
                .flat_map(|p| [255, 255, 255, ((p[0] as u16 + p[1] as u16 + p[2] as u16) / 3) as u8])
                .collect(),
        ),
        BitmapBuffer::Rgba(rgba) => (true, rgba),
    };
    Bitmap { width, height, left: glyph.left, top: glyph.top, colored, rgba }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A private use character the terminal font lacks is the bundled
    /// symbols' (Nerd Fonts'), whatever else the system has at it: a
    /// FontAwesome installed on Linux has another house at U+F015.
    #[test]
    fn private_use_comes_from_the_bundled_symbols() {
        register_embedded_fonts().unwrap();
        let fonts = Fonts::new(&[default_family()], crate::theme::FONT_POINTS, 1.0).unwrap();
        let symbols = fonts
            .rasterizer
            .borrow_mut()
            .load_font(&FontDesc::new(SYMBOLS_FAMILY, Style::Description { slant: Slant::Normal, weight: Weight::Normal }), fonts.size)
            .unwrap();
        for ch in ['\u{F015}', '\u{F07B}', '\u{F0001}'] {
            let drawn = fonts.rasterize(ch, face_for(false, false)).unwrap();
            let key = GlyphKey { font_key: symbols, character: ch, size: fonts.size };
            let bundled = to_bitmap(fonts.rasterizer.borrow_mut().get_glyph(key).unwrap());
            assert!(same(&drawn, &bundled), "{ch:?}: {}x{} drawn, {}x{} bundled", drawn.width, drawn.height, bundled.width, bundled.height);
        }
    }

    /// A character the terminal font lacks comes from the first further
    /// family that has it, before the system's fallback, which takes Noto
    /// Sans Mono CJK JP for a kanji here.
    #[test]
    fn what_the_terminal_font_lacks_comes_from_the_next_family() {
        register_embedded_fonts().unwrap();
        let family = "Noto Serif CJK JP";
        assert!(family_exists(family), "the test draws with {family}");
        let points = crate::theme::FONT_POINTS;
        let draw = |families: &[&str]| Fonts::new(families, points, 1.0).unwrap().rasterize('\u{65E5}', face_for(false, false)).unwrap();
        let drawn = draw(&[default_family(), family]);
        assert!(same(&drawn, &draw(&[family])));
        assert!(!same(&drawn, &draw(&[default_family()])));
    }

    fn same(a: &Bitmap, b: &Bitmap) -> bool {
        (a.width, a.height, a.left, a.top, &a.rgba) == (b.width, b.height, b.left, b.top, &b.rgba)
    }
}
