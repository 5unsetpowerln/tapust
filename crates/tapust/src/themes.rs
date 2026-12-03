//! The themes tapust ships: ghostty's theme collection (iTerm2-Color-Schemes,
//! MIT, see themes/LICENSE) as TOML theme files, embedded as a gzipped tar
//! and read when a theme is not among the user's own.

use std::io::Read;

static ARCHIVE: &[u8] = include_bytes!("../themes/themes.tgz");

/// The name of the theme at `path` in the archive.
fn name(path: &str) -> Option<&str> {
    path.strip_prefix("themes/")?.strip_suffix(".toml")
}

/// The TOML file of the bundled theme `name`, if there is one.
pub fn bundled(name: &str) -> Option<Vec<u8>> {
    let tar = gunzip(ARCHIVE);
    files(&tar).find(|(path, _)| self::name(path) == Some(name)).map(|(_, data)| data.to_vec())
}

/// The names of the bundled themes.
#[cfg(test)]
pub fn names() -> Vec<String> {
    let tar = gunzip(ARCHIVE);
    files(&tar).filter_map(|(path, _)| name(path).map(str::to_owned)).collect()
}

fn gunzip(data: &'static [u8]) -> Vec<u8> {
    let mut tar = Vec::new();
    flate2::read::GzDecoder::new(data).read_to_end(&mut tar).expect("the bundled themes decompress");
    tar
}

/// The regular files of a tar archive (ustar or GNU headers), by name.
fn files(tar: &[u8]) -> impl Iterator<Item = (&str, &[u8])> {
    let mut at = 0;
    std::iter::from_fn(move || {
        loop {
            let header = tar.get(at..at + 512)?;
            if header.iter().all(|&b| b == 0) {
                return None;
            }
            let field = |range: std::ops::Range<usize>| {
                let bytes = &header[range];
                &bytes[..bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len())]
            };
            let size = std::str::from_utf8(field(124..136)).ok()?;
            let size = usize::from_str_radix(size.trim(), 8).ok()?;
            let data = tar.get(at + 512..at + 512 + size)?;
            at += 512 + size.div_ceil(512) * 512;
            if matches!(header[156], b'0' | 0) {
                return Some((std::str::from_utf8(field(0..100)).ok()?, data));
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bundled_themes_are_ghosttys() {
        let names = names();
        assert_eq!(names.len(), 890);
        assert!(names.iter().all(|n| n.is_ascii() && !n.contains('/')), "{names:?}");
        let theme = crate::scheme::parse("toml", &bundled("Tomorrow Night").expect("Tomorrow Night")).unwrap();
        assert_eq!(theme.background, term::Rgb { r: 0x1d, g: 0x1f, b: 0x21 });
        assert_eq!(bundled("tomorrow night"), None);
        assert_eq!(bundled("Tomorrow Night.toml"), None);
        assert_eq!(bundled("Nope"), None);
    }

    // Every bundled theme is a theme file tapust reads.
    #[test]
    fn every_bundled_theme_reads() {
        let tar = gunzip(ARCHIVE);
        for (path, data) in files(&tar) {
            let theme = crate::scheme::parse("toml", data);
            assert!(name(path).is_some() && theme.is_ok(), "{path}: {theme:?}");
        }
    }
}
