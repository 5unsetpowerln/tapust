use std::sync::Arc;

use skrifa::raw::types::NameId;

use super::*;

fn fonts() -> Fonts {
    Fonts::new(DEFAULT_FAMILY, 12.0, 1.0).unwrap()
}

fn family_of(typeface: &Typeface) -> String {
    let names = typeface.font.names();
    let name = names.get(NameId::FAMILY_NAME).and_then(|name| name.english_or_first());
    name.map(|name| name.name().chars().collect()).unwrap_or_default()
}

#[test]
fn private_use_comes_from_the_bundled_symbols_unless_the_family_has_it() {
    let fonts = fonts();
    // nf-fa-home, which JetBrains Mono lacks and FontAwesome has.
    let (typeface, _) = fonts.pick('\u{F015}', 0, None);
    assert!(Arc::ptr_eq(&typeface, &catalog::symbols()));
    // A Powerline symbol JetBrains Mono has.
    let (typeface, _) = fonts.pick('\u{E0A0}', 0, None);
    assert!(Arc::ptr_eq(&typeface, &fonts.faces[0]));
    assert!(fonts.rasterize('\u{F015}', 0).is_some_and(|b| b.width > 0 && !b.colored));
}

#[test]
fn kanji_and_kana_come_from_a_system_cjk_font() {
    let fonts = fonts();
    // A kanji, a hiragana and the ideographic comma.
    for (ch, face) in [('\u{6F22}', 0), ('\u{3042}', 0), ('\u{3001}', 0), ('\u{6F22}', 1)] {
        let (typeface, _) = fonts.pick(ch, face, None);
        assert!(typeface.cjk, "{ch} from {}", family_of(&typeface));
        assert!(fonts.rasterize(ch, face).is_some_and(|b| b.width > 8 || ch == '\u{3001}'));
    }
    // This system's fonts, by the fallback rule: the Japanese-named face of
    // the right weight, and the sans before the serif.
    assert_eq!(family_of(&fonts.pick('\u{6F22}', 0, None).0), "Noto Sans CJK JP");
}

#[test]
fn emoji_presentation_is_colored_and_text_presentation_is_not() {
    let fonts = fonts();
    // A grinning face; a heavy black heart, text unless VS16 asks for
    // emoji; a watch, emoji unless VS15 asks for text.
    let emoji = fonts.rasterize('\u{1F600}', 0).unwrap();
    assert!(emoji.colored && emoji.width > 0);
    let (heart, _) = fonts.pick('\u{2764}', 0, None);
    assert!(!heart.color, "U+2764 from {}", family_of(&heart));
    assert!(fonts.rasterize_cluster("\u{2764}\u{FE0F}", 0).unwrap().colored);
    assert!(!fonts.rasterize_cluster("\u{231A}\u{FE0E}", 0).unwrap().colored);
}

#[test]
fn clusters_render_one_bitmap() {
    let fonts = fonts();
    let e = fonts.rasterize('e', 0).unwrap();
    let accented = fonts.rasterize_cluster("e\u{301}", 0).unwrap();
    assert!(!accented.colored && accented.top > e.top && accented.width <= fonts.cell_width + 2);
    // A man; then the flag of Japan, a family by ZWJ, and thumbs up with a
    // skin tone.
    let man = fonts.rasterize('\u{1F468}', 0).unwrap();
    for cluster in ["\u{1F1EF}\u{1F1F5}", "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}", "\u{1F44D}\u{1F3FD}"] {
        let bitmap = fonts.rasterize_cluster(cluster, 0).unwrap();
        // One ligature the size of one emoji, not its parts side by side.
        assert!(bitmap.colored && bitmap.width == man.width && bitmap.height == man.height, "{cluster}");
    }
}

#[test]
fn a_character_no_font_has_is_the_families_notdef() {
    let fonts = fonts();
    // Unassigned in the Greek block.
    let (typeface, glyph) = fonts.pick('\u{378}', 0, None);
    assert!(Arc::ptr_eq(&typeface, &fonts.faces[0]) && glyph == GlyphId::NOTDEF);
    assert!(fonts.rasterize('\u{378}', 0).is_some_and(|b| b.width > 0));
}

#[test]
fn families_exist_by_name() {
    assert!(family_exists("JetBrains Mono"));
    assert!(family_exists("jetbrainsmono"));
    assert!(family_exists("monospace"));
    assert!(family_exists("DejaVu Sans Mono"));
    assert!(!family_exists("No Such Family Xyzzy"));
    assert!(matches!(Fonts::new("No Such Family Xyzzy", 12.0, 1.0), Err(Error::NoFamily(_))));
}

#[test]
fn a_system_family_and_its_missing_faces() {
    // DejaVu Sans Mono has four faces; its bold is not its regular.
    let fonts = Fonts::new("DejaVu Sans Mono", 12.0, 1.0).unwrap();
    assert!(!Arc::ptr_eq(&fonts.faces[0], &fonts.faces[1]));
    // Noto Sans Mono CJK JP has no italic: italic takes the upright faces.
    let fonts = Fonts::new("Noto Sans Mono CJK JP", 12.0, 1.0).unwrap();
    assert!(Arc::ptr_eq(&fonts.faces[0], &fonts.faces[2]) && Arc::ptr_eq(&fonts.faces[1], &fonts.faces[3]));
}
