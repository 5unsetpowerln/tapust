//! A one-line text entry's text, cursor and selection, edited with the keys
//! GTK's entries take: the search box, the command palette's query, the
//! title dialogs and tmux's prompts.

use winit::keyboard::{Key, ModifiersState as M, NamedKey};

use crate::bindings::Press;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LineEdit {
    text: String,
    /// The cursor's byte offset.
    cursor: usize,
    /// Where the selection started; it ends at the cursor.
    anchor: Option<usize>,
}

/// What a key did to the entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edit {
    /// The text changed.
    Changed,
    /// Only the cursor or the selection moved.
    Moved,
    /// The key asks to paste the clipboard at the cursor.
    Paste,
    /// The key asks to copy the selection.
    Copy,
    /// The entry does not take the key.
    Ignored,
}

impl LineEdit {
    /// An entry holding `text` with the cursor at its end.
    pub fn new(text: &str) -> LineEdit {
        LineEdit { text: text.to_owned(), cursor: text.len(), anchor: None }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn set_text(&mut self, text: &str) {
        *self = LineEdit::new(text);
    }

    pub fn select_all(&mut self) {
        self.anchor = Some(0);
        self.cursor = self.text.len();
    }

    /// The cursor as a character index.
    pub fn cursor_chars(&self) -> usize {
        self.text[..self.cursor].chars().count()
    }

    /// The selected characters, as a range of character indices.
    pub fn selection_chars(&self) -> Option<std::ops::Range<usize>> {
        let (start, end) = self.selection()?;
        Some(self.text[..start].chars().count()..self.text[..end].chars().count())
    }

    pub fn selected(&self) -> Option<&str> {
        self.selection().map(|(start, end)| &self.text[start..end])
    }

    fn selection(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        (anchor != self.cursor).then(|| (anchor.min(self.cursor), anchor.max(self.cursor)))
    }

    fn delete_selection(&mut self) -> bool {
        let Some((start, end)) = self.selection() else {
            self.anchor = None;
            return false;
        };
        self.text.replace_range(start..end, "");
        self.cursor = start;
        self.anchor = None;
        true
    }

    /// Types `s` over the selection; line breaks become spaces.
    pub fn insert(&mut self, s: &str) {
        self.delete_selection();
        let s: String = s.chars().map(|c| if c == '\n' || c == '\r' { ' ' } else { c }).filter(|c| !c.is_control()).collect();
        self.text.insert_str(self.cursor, &s);
        self.cursor += s.len();
    }

    fn prev(&self, at: usize) -> usize {
        self.text[..at].char_indices().next_back().map_or(0, |(i, _)| i)
    }

    fn next(&self, at: usize) -> usize {
        self.text[at..].chars().next().map_or(at, |c| at + c.len_utf8())
    }

    /// The start of the word before `at`, as GTK moves by words.
    fn word_back(&self, mut at: usize) -> usize {
        while at > 0 && !self.text[self.prev(at)..].starts_with(char::is_alphanumeric) {
            at = self.prev(at);
        }
        while at > 0 && self.text[self.prev(at)..].starts_with(char::is_alphanumeric) {
            at = self.prev(at);
        }
        at
    }

    fn word_forward(&self, mut at: usize) -> usize {
        let len = self.text.len();
        while at < len && !self.text[at..].starts_with(char::is_alphanumeric) {
            at = self.next(at);
        }
        while at < len && self.text[at..].starts_with(char::is_alphanumeric) {
            at = self.next(at);
        }
        at
    }

    /// Moves the cursor to `to`, extending the selection with Shift.
    fn move_to(&mut self, to: usize, extend: bool) -> Edit {
        if extend {
            self.anchor.get_or_insert(self.cursor);
        } else {
            self.anchor = None;
        }
        self.cursor = to;
        Edit::Moved
    }

    /// Edits with a key that is not plain typing, which `insert` takes.
    pub fn key(&mut self, press: &Press) -> Edit {
        let (ctrl, shift) = (press.mods.contains(M::CONTROL), press.mods.contains(M::SHIFT));
        let alt = press.mods.intersects(M::ALT | M::SUPER);
        if alt {
            return Edit::Ignored;
        }
        match &press.key {
            Key::Named(NamedKey::Backspace) => {
                if !self.delete_selection() {
                    let from = if ctrl { self.word_back(self.cursor) } else { self.prev(self.cursor) };
                    self.text.replace_range(from..self.cursor, "");
                    self.cursor = from;
                }
                Edit::Changed
            }
            Key::Named(NamedKey::Delete) if shift && !ctrl => Edit::Ignored,
            Key::Named(NamedKey::Delete) => {
                if !self.delete_selection() {
                    let to = if ctrl { self.word_forward(self.cursor) } else { self.next(self.cursor) };
                    self.text.replace_range(self.cursor..to, "");
                }
                Edit::Changed
            }
            Key::Named(NamedKey::ArrowLeft) => {
                let to = match (ctrl, self.selection()) {
                    (true, _) => self.word_back(self.cursor),
                    (false, Some((start, _))) if !shift => start,
                    _ => self.prev(self.cursor),
                };
                self.move_to(to, shift)
            }
            Key::Named(NamedKey::ArrowRight) => {
                let to = match (ctrl, self.selection()) {
                    (true, _) => self.word_forward(self.cursor),
                    (false, Some((_, end))) if !shift => end,
                    _ => self.next(self.cursor),
                };
                self.move_to(to, shift)
            }
            Key::Named(NamedKey::Home) => self.move_to(0, shift),
            Key::Named(NamedKey::End) => self.move_to(self.text.len(), shift),
            Key::Named(NamedKey::Insert) if shift && !ctrl => Edit::Paste,
            Key::Named(NamedKey::Insert) if ctrl && !shift => Edit::Copy,
            Key::Character(c) if ctrl && !shift => match c.as_str() {
                "a" => {
                    self.select_all();
                    Edit::Moved
                }
                "v" => Edit::Paste,
                "c" => Edit::Copy,
                _ => Edit::Ignored,
            },
            _ => Edit::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bindings::tests::{ch, named, press};

    #[test]
    fn typing_replaces_the_selection_and_keys_move_and_delete() {
        let mut e = LineEdit::new("hello world");
        e.select_all();
        e.insert("abc");
        assert_eq!((e.text(), e.cursor_chars()), ("abc", 3));
        e.key(&press(named(NamedKey::ArrowLeft), M::empty()));
        e.insert("\u{e9}");
        assert_eq!(e.text(), "ab\u{e9}c");
        assert_eq!(e.key(&press(named(NamedKey::Backspace), M::empty())), Edit::Changed);
        assert_eq!(e.text(), "abc");
        e.key(&press(named(NamedKey::Home), M::empty()));
        e.key(&press(named(NamedKey::Delete), M::empty()));
        assert_eq!((e.text(), e.cursor_chars()), ("bc", 0));
        e.key(&press(named(NamedKey::End), M::SHIFT));
        assert_eq!(e.selected(), Some("bc"));
        e.insert("x\ny");
        assert_eq!(e.text(), "x y");
    }

    #[test]
    fn ctrl_moves_and_deletes_by_words() {
        let mut e = LineEdit::new("cd /usr/local");
        e.key(&press(named(NamedKey::Backspace), M::CONTROL));
        assert_eq!(e.text(), "cd /usr/");
        e.key(&press(named(NamedKey::ArrowLeft), M::CONTROL));
        assert_eq!(e.cursor_chars(), 4);
        e.key(&press(named(NamedKey::ArrowRight), M::CONTROL | M::SHIFT));
        assert_eq!(e.selected(), Some("usr"));
        assert_eq!(e.key(&press(ch("v"), M::CONTROL)), Edit::Paste);
        assert_eq!(e.key(&press(ch("q"), M::CONTROL)), Edit::Ignored);
    }
}
