//! Which profiles are chosen, how often and how lately: the profile list
//! puts first those chosen much and lately, from a file kept across runs.
//!
//! Each profile has a score that halves every `HALF_LIFE` and grows by one
//! each time it is chosen, so a profile chosen often stays above one chosen
//! once, and one no longer chosen sinks.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// The time after which a choice counts half, in seconds: a week.
const HALF_LIFE: f64 = 7.0 * 24.0 * 3600.0;

/// A profile's score when it was last chosen, and when (Unix seconds).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Use {
    score: f64,
    at: f64,
}

impl Use {
    /// The score at `now`, halved for every half-life since.
    fn score(&self, now: f64) -> f64 {
        self.score * 0.5f64.powf((now - self.at).max(0.0) / HALF_LIFE)
    }
}

/// The profiles' uses, by name.
#[derive(Debug, Default, PartialEq)]
pub struct Uses(HashMap<String, Use>);

impl Uses {
    /// `name` chosen at `now`.
    pub fn choose(&mut self, name: &str, now: f64) {
        let score = self.0.get(name).map_or(0.0, |u| u.score(now)) + 1.0;
        self.0.insert(name.to_owned(), Use { score, at: now });
    }

    /// The score of `name` at `now`; 0 for a profile never chosen.
    pub fn score(&self, name: &str, now: f64) -> f64 {
        self.0.get(name).map_or(0.0, |u| u.score(now))
    }

    /// The file's lines: the score, when, and the name, separated by tabs.
    fn parse(text: &str) -> Uses {
        let uses = text.lines().filter_map(|line| {
            let mut fields = line.splitn(3, '\t');
            let score = fields.next()?.parse().ok()?;
            let at = fields.next()?.parse().ok()?;
            Some((fields.next()?.to_owned(), Use { score, at }))
        });
        Uses(uses.collect())
    }

    fn text(&self) -> String {
        let mut names: Vec<&String> = self.0.keys().collect();
        names.sort();
        names.iter().map(|name| format!("{}\t{}\t{name}\n", self.0[*name].score, self.0[*name].at)).collect()
    }
}

thread_local! {
    /// The uses read from the file, the first time they are needed.
    static USES: RefCell<Option<Uses>> = const { RefCell::new(None) };
}

/// Now, in Unix seconds.
pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// The scores of `names` now.
pub fn scores(names: &[&str]) -> Vec<f64> {
    let now = now();
    with_uses(|uses| names.iter().map(|name| uses.score(name, now)).collect())
}

/// `name` was chosen: its use is counted and kept in the file. The order
/// of the profiles is only a convenience, so a file that cannot be written
/// is passed over.
pub fn chosen(name: &str) {
    let text = with_uses(|uses| {
        uses.choose(name, now());
        uses.text()
    });
    if let Some(path) = path() {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, text);
    }
}

fn with_uses<T>(f: impl FnOnce(&mut Uses) -> T) -> T {
    USES.with_borrow_mut(|uses| {
        let uses = uses.get_or_insert_with(|| {
            path().and_then(|path| std::fs::read_to_string(path).ok()).map_or_else(Uses::default, |t| Uses::parse(&t))
        });
        f(uses)
    })
}

/// The file of the uses, among the user's state rather than the
/// configuration: `%LOCALAPPDATA%\tapust\profile-uses` on Windows,
/// `$XDG_STATE_HOME/tapust/profile-uses` (`~/.local/state` without it)
/// elsewhere.
fn path() -> Option<PathBuf> {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let dir = if cfg!(windows) {
        var("LOCALAPPDATA")?
    } else {
        var("XDG_STATE_HOME").or_else(|| crate::config::home().map(|home| home.join(".local/state")))?
    };
    Some(dir.join("tapust").join("profile-uses"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: f64 = 24.0 * 3600.0;

    // A profile chosen often stays above one chosen once, also when the
    // other was chosen last; one no longer chosen sinks below one chosen
    // now and then lately.
    #[test]
    fn profiles_chosen_often_and_lately_score_highest() {
        let mut uses = Uses::default();
        for day in 0..10 {
            uses.choose("Ubuntu", f64::from(day) * DAY);
        }
        uses.choose("cmd", 10.0 * DAY);
        assert!(uses.score("Ubuntu", 10.0 * DAY) > uses.score("cmd", 10.0 * DAY));
        assert_eq!(uses.score("never", 10.0 * DAY), 0.0);
        // A month later, two recent choices outweigh many old ones.
        uses.choose("cmd", 40.0 * DAY);
        uses.choose("cmd", 41.0 * DAY);
        assert!(uses.score("cmd", 41.0 * DAY) > uses.score("Ubuntu", 41.0 * DAY));
        // A score halves in a half-life.
        let half = uses.score("cmd", 41.0 * DAY + HALF_LIFE) / uses.score("cmd", 41.0 * DAY);
        assert!((half - 0.5).abs() < 1e-9, "{half}");
    }

    // The file keeps every use, with names that have blanks and tabs.
    #[test]
    fn uses_survive_the_file() {
        let mut uses = Uses::default();
        uses.choose("Windows PowerShell", 100.0);
        uses.choose("a\tb", 200.0);
        uses.choose("Windows PowerShell", 300.0);
        assert_eq!(Uses::parse(&uses.text()), uses);
        assert_eq!(Uses::parse("bad line\n1\t2\tok\n"), Uses([("ok".to_owned(), Use { score: 1.0, at: 2.0 })].into()));
    }
}
