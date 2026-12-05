//! Where fonts come from: the bundled fonts, the system's fonts, and which
//! system font draws a character the configured family lacks.
//!
//! The fallback rule ranks every system face for a character and takes the
//! first that has it. In order of precedence, it prefers:
//!
//! 1. color fonts for characters with emoji presentation, and others for
//!    the rest;
//! 2. for CJK characters, faces named in a CJK language, in the order of
//!    `cjk_languages` (Han characters and CJK punctuation are drawn
//!    differently in each);
//! 3. monospaced faces;
//! 4. the face's italic or upright style;
//! 5. the weight nearest the face's (a variable weight matches any);
//! 6. the width nearest normal;
//! 7. the family name, then the PostScript name, so the order is total.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Once, OnceLock};

use fontdb::{Database, Family, ID, Language, Query, Source, Stretch, Style, Weight};
use skrifa::font::glyph::bitmap::BitmapSource;
use skrifa::font::{Blob, Font};
use skrifa::raw::{FontRef, TableProvider};
use skrifa::{GlyphId, Tag};

use crate::{DEFAULT_FAMILY, Error, Face};

/// ghostty's default fonts, bundled: JetBrains Mono 2.304 (OFL) and Symbols
/// Nerd Font 3.4.0 (MIT).
const BUNDLED: [&[u8]; 5] = [
    include_bytes!("../fonts/JetBrainsMono-Regular.ttf"),
    include_bytes!("../fonts/JetBrainsMono-Bold.ttf"),
    include_bytes!("../fonts/JetBrainsMono-Italic.ttf"),
    include_bytes!("../fonts/JetBrainsMono-BoldItalic.ttf"),
    include_bytes!("../fonts/SymbolsNerdFont-Regular.ttf"),
];

/// The bundled family that draws the private-use characters the configured
/// family lacks.
const SYMBOLS: &str = "Symbols Nerd Font";

const WGHT: Tag = Tag::new(b"wght");

/// A face of a font, at the weight it draws.
pub(crate) struct Typeface {
    /// Unique among typefaces, to key caches by.
    pub id: usize,
    pub font: Font,
    /// Whether its glyphs are color bitmaps.
    pub color: bool,
    /// Whether its family is named in a CJK language.
    pub cjk: bool,
}

impl Typeface {
    pub fn glyph(&self, ch: char) -> Option<GlyphId> {
        self.font.charmap().map_unicode(ch).filter(|&glyph| glyph != GlyphId::NOTDEF)
    }
}

/// Where a face comes from: the bundled fonts, or a scan of the system's,
/// whose faces' ids are its own.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Origin {
    Bundled,
    /// The scan's generation.
    System(u64),
}

static BUNDLED_FONTS: LazyLock<Database> = LazyLock::new(|| {
    let mut db = Database::new();
    for data in BUNDLED {
        db.load_font_source(Source::Binary(Arc::new(data)));
    }
    db
});

/// The system's fonts as one scan found them, with what the fallback rule
/// ranks them by.
struct System {
    /// Tells the scans apart, whose faces' ids are their own.
    generation: u64,
    db: Database,
    candidates: Vec<Candidate>,
    /// Candidate indices in fallback order for each face, emoji presentation
    /// and CJK-ness of a character, sorted when first needed.
    orders: [OnceLock<Box<[usize]>>; 16],
}

/// The last scan of the system's fonts.
static SYSTEM: Mutex<Option<Arc<System>>> = Mutex::new(None);

/// The typefaces made, by where their face comes from, its id and the
/// weight they draw at (0 for a face that is not variable).
type Typefaces = HashMap<(Origin, ID, u16), Arc<Typeface>>;
static TYPEFACES: LazyLock<Mutex<Typefaces>> = LazyLock::new(Default::default);

/// The fallback typeface chosen for each character, face and emoji
/// presentation.
type Chosen = HashMap<(char, Face, bool), Option<Arc<Typeface>>>;
static CHOSEN: LazyLock<Mutex<Chosen>> = LazyLock::new(Default::default);

/// The system's fonts as last scanned, scanned the first time they are
/// needed.
fn system() -> Arc<System> {
    SYSTEM.lock().unwrap().get_or_insert_with(|| Arc::new(System::scan())).clone()
}

/// Scans the system's fonts again, for those installed since the last
/// scan, and makes later lookups and fallbacks take them; the typefaces in
/// use keep their fonts.
fn rescan() -> Arc<System> {
    let system = Arc::new(System::scan());
    *SYSTEM.lock().unwrap() = Some(system.clone());
    let current = Origin::System(system.generation);
    TYPEFACES.lock().unwrap().retain(|(origin, _, _), _| *origin == Origin::Bundled || *origin == current);
    CHOSEN.lock().unwrap().clear();
    system
}

/// Starts scanning the system's fonts on another thread, so the first
/// lookup that needs them finds them ready.
pub fn warm_up() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        // Without the thread, the first lookup scans.
        let _ = std::thread::Builder::new().name("font-scan".into()).spawn(|| {
            system();
        });
    });
}

/// Whether a bundled or installed font has the family `name`, or `name` is
/// `monospace`, which names the default family. A family the last scan of
/// the system's fonts lacks is looked for in a new scan, so that a font
/// installed while tapust runs is found when the configuration is read
/// again.
pub fn family_exists(name: &str) -> bool {
    let name = resolve(name);
    family_name(&BUNDLED_FONTS, name).is_some()
        || family_name(&system().db, name).is_some()
        || family_name(&rescan().db, name).is_some()
}

fn resolve(name: &str) -> &str {
    if same_family(name, "monospace") { DEFAULT_FAMILY } else { name }
}

/// fontconfig's comparison of family names: blanks and case do not count.
fn same_family(a: &str, b: &str) -> bool {
    let key = |s: &str| s.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect::<String>();
    key(a) == key(b)
}

/// The name `db` gives the family `name`.
fn family_name<'a>(db: &'a Database, name: &str) -> Option<&'a str> {
    db.faces()
        .flat_map(|face| &face.families)
        .map(|(family, _)| family.as_str())
        .find(|family| same_family(family, name))
}

/// The weight `face` asks for.
fn weight(face: Face) -> u16 {
    if face & 1 != 0 { Weight::BOLD.0 } else { Weight::NORMAL.0 }
}

/// The faces of the family `name` by `Face`, bundled or else installed. A
/// missing bold or italic face takes the nearest the family has, as CSS
/// matches them: the regular one, or the bold one for bold italic.
pub(crate) fn family(name: &str) -> Result<[Arc<Typeface>; 4], Error> {
    let name = resolve(name);
    if let Some(family) = family_name(&BUNDLED_FONTS, name) {
        return faces(Origin::Bundled, &BUNDLED_FONTS, family);
    }
    let system = system();
    let family = family_name(&system.db, name).ok_or_else(|| Error::NoFamily(name.to_owned()))?;
    faces(Origin::System(system.generation), &system.db, family)
}

/// The four faces of `family` of `db`, as `family` takes them.
fn faces(origin: Origin, db: &Database, family: &str) -> Result<[Arc<Typeface>; 4], Error> {
    let face = |face: Face| {
        let query = Query {
            families: &[Family::Name(family)],
            weight: Weight(weight(face)),
            stretch: Stretch::Normal,
            style: if face & 2 != 0 { Style::Italic } else { Style::Normal },
        };
        db.query(&query).and_then(|id| typeface(origin, db, id, weight(face)))
    };
    let faces: Option<Vec<_>> = (0..4).map(face).collect();
    faces.and_then(|faces| faces.try_into().ok()).ok_or_else(|| Error::Unreadable(family.to_owned()))
}

/// The bundled symbols font.
pub(crate) fn symbols() -> Arc<Typeface> {
    static SYMBOLS_FACE: LazyLock<Arc<Typeface>> = LazyLock::new(|| {
        let db = &*BUNDLED_FONTS;
        let query = Query { families: &[Family::Name(SYMBOLS)], ..Query::default() };
        db.query(&query)
            .and_then(|id| typeface(Origin::Bundled, db, id, Weight::NORMAL.0))
            .expect("the bundled symbols font")
    });
    SYMBOLS_FACE.clone()
}

/// The typeface of the face `id` of `db` at `weight`, shared by everyone
/// who asks for it. `weight` sets the weight axis of a variable font.
fn typeface(origin: Origin, db: &Database, id: ID, weight: u16) -> Option<Arc<Typeface>> {
    static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
    let variable = db.with_face_data(id, has_weight_axis).unwrap_or(false);
    let key = (origin, id, if variable { weight } else { 0 });
    let mut typefaces = TYPEFACES.lock().unwrap();
    if let Some(typeface) = typefaces.get(&key) {
        return Some(typeface.clone());
    }
    let info = db.face(id)?;
    let (Source::Binary(data) | Source::SharedFile(_, data)) = &info.source else { return None };
    let mut font = Font::new(Blob::from(data.clone()), info.index)?;
    if variable {
        font = font.instance_builder().variations([(WGHT, f32::from(weight))]).build();
    }
    let color = matches!(font.bitmap_strikes().source(), Some(BitmapSource::Cbdt | BitmapSource::Sbix));
    let cjk = info.families.iter().any(|(_, language)| CJK_LANGUAGES.iter().any(|group| group.contains(language)));
    let typeface = Arc::new(Typeface { id: NEXT_ID.fetch_add(1, Ordering::Relaxed), font, color, cjk });
    typefaces.insert(key, typeface.clone());
    Some(typeface)
}

fn has_weight_axis(data: &[u8], index: u32) -> bool {
    let fvar = FontRef::from_index(data, index).and_then(|font| font.fvar());
    fvar.and_then(|fvar| fvar.axes()).is_ok_and(|axes| axes.iter().any(|axis| axis.axis_tag() == WGHT))
}

/// Whether the face `index` of `data` maps `ch` to a glyph.
fn covers(data: &[u8], index: u32, ch: char) -> bool {
    let cmap = FontRef::from_index(data, index).and_then(|font| font.cmap());
    cmap.is_ok_and(|cmap| cmap.map_codepoint(ch).is_some_and(|glyph| glyph != GlyphId::NOTDEF))
}

/// The system font that draws `ch` in `face`, by the fallback rule, with
/// emoji presentation if `emoji`. Remembered per character.
pub(crate) fn fallback(ch: char, face: Face, emoji: bool) -> Option<Arc<Typeface>> {
    if let Some(chosen) = CHOSEN.lock().unwrap().get(&(ch, face, emoji)) {
        return chosen.clone();
    }
    let system = system();
    let order = system.order(face, emoji, cjk(ch));
    let found = order.iter().map(|&i| &system.candidates[i]).find(|candidate| {
        system.db.with_face_data(candidate.id, |data, index| covers(data, index, ch)).unwrap_or(false)
    });
    let origin = Origin::System(system.generation);
    let chosen = found.and_then(|candidate| typeface(origin, &system.db, candidate.id, weight(face)));
    CHOSEN.lock().unwrap().insert((ch, face, emoji), chosen.clone());
    chosen
}

/// What the fallback rule knows of a system face.
struct Candidate {
    id: ID,
    color: bool,
    monospaced: bool,
    italic: bool,
    /// None for a variable font with a weight axis, which draws any weight.
    weight: Option<u16>,
    stretch: u16,
    /// The position in `cjk_languages` of the first language the face's
    /// names are in, or past its end.
    cjk_rank: usize,
    family: String,
    postscript_name: String,
}

impl System {
    fn scan() -> System {
        let mut db = Database::new();
        db.load_system_fonts();
        let ids: Vec<ID> = db.faces().map(|face| face.id).collect();
        for id in ids {
            // SAFETY: maps the font file for the life of the process, as
            // FreeType mapped the files it opened: a file rewritten
            // meanwhile reads as it changes.
            if unsafe { db.make_shared_face_data(id) }.is_none() {
                db.remove_face(id);
            }
        }
        let languages = cjk_languages();
        let candidates = db.faces().filter_map(|face| Candidate::new(&db, face, &languages)).collect();
        static GENERATION: AtomicU64 = AtomicU64::new(0);
        let generation = GENERATION.fetch_add(1, Ordering::Relaxed);
        System { generation, db, candidates, orders: Default::default() }
    }

    /// The candidates in fallback order for characters of `face`, with
    /// emoji presentation if `emoji`, CJK if `cjk`.
    fn order(&self, face: Face, emoji: bool, cjk: bool) -> &[usize] {
        self.orders[face | (emoji as usize) << 2 | (cjk as usize) << 3].get_or_init(|| {
            let mut order: Vec<usize> = (0..self.candidates.len()).collect();
            order.sort_by(|&a, &b| {
                let (a, b) = (&self.candidates[a], &self.candidates[b]);
                a.rank(face, emoji, cjk).cmp(&b.rank(face, emoji, cjk))
            });
            order.into()
        })
    }
}

impl Candidate {
    fn new(db: &Database, face: &fontdb::FaceInfo, languages: &[&[Language]]) -> Option<Candidate> {
        let (drawable, color, variable) = db.with_face_data(face.id, |data, index| {
            let font = FontRef::from_index(data, index).ok()?;
            let has = |tag: &[u8; 4]| font.table_data(Tag::new(tag)).is_some();
            let color = has(b"CBDT") || has(b"sbix");
            let outlines = has(b"glyf") || has(b"CFF ") || has(b"CFF2");
            Some((outlines || color, color, has_weight_axis(data, index)))
        })??;
        if !drawable {
            return None;
        }
        let cjk_rank = languages
            .iter()
            .position(|group| face.families.iter().any(|(_, language)| group.contains(language)))
            .unwrap_or(languages.len());
        Some(Candidate {
            id: face.id,
            color,
            monospaced: face.monospaced,
            italic: face.style != Style::Normal,
            weight: (!variable).then_some(face.weight.0),
            stretch: face.stretch.to_number(),
            cjk_rank,
            family: face.families[0].0.clone(),
            postscript_name: face.post_script_name.clone(),
        })
    }

    /// The sort key of the fallback rule; lower ranks first.
    fn rank(&self, face: Face, emoji: bool, cjk: bool) -> impl Ord + '_ {
        (
            self.color != emoji,
            if cjk { self.cjk_rank } else { 0 },
            !self.monospaced,
            self.italic != (face & 2 != 0),
            self.weight.map_or(0, |w| w.abs_diff(weight(face))),
            self.stretch.abs_diff(Stretch::Normal.to_number()),
            self.family.as_str(),
            self.postscript_name.as_str(),
        )
    }
}

/// Japanese, Korean, simplified, traditional and Hong Kong Chinese, as the
/// languages of font names.
const CJK_LANGUAGES: [&[Language]; 5] = [
    &[Language::Japanese_Japan],
    &[Language::Korean_Korea],
    &[Language::Chinese_PeoplesRepublicOfChina, Language::Chinese_Singapore],
    &[Language::Chinese_Taiwan],
    &[Language::Chinese_HongKongSAR, Language::Chinese_MacaoSAR],
];

/// The CJK languages whose fonts draw shared characters, in order of
/// preference: the locale's first, then the order of `CJK_LANGUAGES`,
/// which Ubuntu configures fontconfig with.
fn cjk_languages() -> Vec<&'static [Language]> {
    let [ja, ko, sc, tc, hk] = CJK_LANGUAGES;
    let locale =
        ["LC_ALL", "LC_CTYPE", "LANG"].iter().find_map(|var| std::env::var(var).ok().filter(|v| !v.is_empty()));
    let locale = locale.unwrap_or_default();
    let preferred = match locale.get(..5).unwrap_or(&locale) {
        l if l.starts_with("ja") => Some(ja),
        l if l.starts_with("ko") => Some(ko),
        "zh_TW" => Some(tc),
        "zh_HK" | "zh_MO" => Some(hk),
        l if l.starts_with("zh") => Some(sc),
        _ => None,
    };
    let mut languages: Vec<&[Language]> = preferred.into_iter().collect();
    languages.extend(CJK_LANGUAGES.into_iter().filter(|group| preferred != Some(*group)));
    languages
}

/// Whether `ch` is in a block of CJK characters: Han, kana, Hangul,
/// Bopomofo, CJK punctuation, symbols and compatibility forms, fullwidth
/// forms.
fn cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1100..=0x11FF
            | 0x2E80..=0x2FDF
            | 0x2FF0..=0x9FFF
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7FF
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFFEF
            | 0x20000..=0x3FFFF
    )
}

pub(crate) fn private_use(ch: char) -> bool {
    matches!(ch, '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..='\u{10FFFF}')
}

/// Unicode's Emoji_Presentation property (emoji-data.txt of Unicode 16.0):
/// characters drawn as emoji unless a variation selector asks for text.
pub(crate) fn emoji_presentation(ch: char) -> bool {
    matches!(
        ch as u32,
        0x231A..=0x231B | 0x23E9..=0x23EC | 0x23F0 | 0x23F3 | 0x25FD..=0x25FE | 0x2614..=0x2615
            | 0x2648..=0x2653 | 0x267F | 0x2693 | 0x26A1 | 0x26AA..=0x26AB | 0x26BD..=0x26BE | 0x26C4..=0x26C5
            | 0x26CE | 0x26D4 | 0x26EA | 0x26F2..=0x26F3 | 0x26F5 | 0x26FA | 0x26FD | 0x2705 | 0x270A..=0x270B
            | 0x2728 | 0x274C | 0x274E | 0x2753..=0x2755 | 0x2757 | 0x2795..=0x2797 | 0x27B0 | 0x27BF
            | 0x2B1B..=0x2B1C | 0x2B50 | 0x2B55 | 0x1F004 | 0x1F0CF | 0x1F18E | 0x1F191..=0x1F19A
            | 0x1F1E6..=0x1F1FF | 0x1F201 | 0x1F21A | 0x1F22F | 0x1F232..=0x1F236 | 0x1F238..=0x1F23A
            | 0x1F250..=0x1F251 | 0x1F300..=0x1F320 | 0x1F32D..=0x1F335 | 0x1F337..=0x1F37C | 0x1F37E..=0x1F393
            | 0x1F3A0..=0x1F3CA | 0x1F3CF..=0x1F3D3 | 0x1F3E0..=0x1F3F0 | 0x1F3F4 | 0x1F3F8..=0x1F43E | 0x1F440
            | 0x1F442..=0x1F4FC | 0x1F4FF..=0x1F53D | 0x1F54B..=0x1F54E | 0x1F550..=0x1F567 | 0x1F57A
            | 0x1F595..=0x1F596 | 0x1F5A4 | 0x1F5FB..=0x1F64F | 0x1F680..=0x1F6C5 | 0x1F6CC | 0x1F6D0..=0x1F6D2
            | 0x1F6D5..=0x1F6D7 | 0x1F6DC..=0x1F6DF | 0x1F6EB..=0x1F6EC | 0x1F6F4..=0x1F6FC | 0x1F7E0..=0x1F7EB
            | 0x1F7F0 | 0x1F90C..=0x1F93A | 0x1F93C..=0x1F945 | 0x1F947..=0x1F9FF | 0x1FA70..=0x1FA7C
            | 0x1FA80..=0x1FA89 | 0x1FA8F..=0x1FAC6 | 0x1FACE..=0x1FADC | 0x1FADF..=0x1FAE9 | 0x1FAF0..=0x1FAF8
    )
}
