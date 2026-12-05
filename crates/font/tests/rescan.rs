//! A font installed after the system's fonts were scanned is found when
//! its family is asked for, as when the configuration is read again: the
//! family the last scan lacks is looked for in a new one.

use std::path::PathBuf;

/// Replaces every `from` in `data` with `to`, of the same length.
fn replace(data: &mut [u8], from: &[u8], to: &[u8]) {
    let mut at = 0;
    while let Some(i) = data[at..].windows(from.len()).position(|w| w == from) {
        data[at + i..at + i + to.len()].copy_from_slice(to);
        at += i + to.len();
    }
}

fn utf16be(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_be_bytes).collect()
}

#[test]
fn a_font_installed_after_the_scan_is_found() {
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("rescan-{}", std::process::id()));
    let fonts = home.join(".local/share/fonts");
    std::fs::create_dir_all(&fonts).expect("the fonts directory");
    // SAFETY: the only test of this program sets HOME, where the scans look
    // for the user's fonts, before any other thread runs.
    unsafe { std::env::set_var("HOME", &home) };
    // The bundled family renamed in its name table, a family no system has.
    let regular = concat!(env!("CARGO_MANIFEST_DIR"), "/fonts/JetBrainsMono-Regular.ttf");
    let mut data = std::fs::read(regular).expect("the bundled font");
    replace(&mut data, b"JetBrains Mono", b"JetBrains Monq");
    replace(&mut data, &utf16be("JetBrains Mono"), &utf16be("JetBrains Monq"));
    assert!(!font::family_exists("JetBrains Monq"), "a family no font has");
    std::fs::write(fonts.join("monq.ttf"), &data).expect("the installed font");
    assert!(font::family_exists("JetBrains Monq"), "the font installed after the scans");
    let _ = std::fs::remove_dir_all(&home);
}
