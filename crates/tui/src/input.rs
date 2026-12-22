//! The line editor.

use unicode_width::UnicodeWidthChar;

#[derive(Debug, Default, Clone)]
pub struct Input {
    pub text: String,
    /// A byte position, always between two characters.
    pub cursor: usize,
    history: Vec<String>,
    /// Where in the history we are, and the draft to come back to.
    at: Option<(usize, String)>,
}

fn width(c: char) -> usize {
    c.width().unwrap_or(0)
}

impl Input {
    pub fn insert(&mut self, t: &str) {
        let t = t.replace("\r\n", "\n").replace('\r', "\n").replace('\t', "    ");
        let t: String = t.chars().filter(|c| *c == '\n' || !c.is_control()).collect();
        self.text.insert_str(self.cursor, &t);
        self.cursor += t.len();
    }

    pub fn set(&mut self, t: String) {
        self.cursor = t.len();
        self.text = t;
    }

    /// Takes the text and remembers it.
    pub fn take(&mut self) -> String {
        self.at = None;
        self.cursor = 0;
        let t = std::mem::take(&mut self.text);
        if !t.trim().is_empty() && self.history.last() != Some(&t) {
            self.history.push(t.clone());
        }
        t
    }

    /// One step to the left: a character with the marks that belong to it.
    fn before(&self) -> usize {
        let mut i = self.cursor;
        for c in self.text[..self.cursor].chars().rev() {
            i -= c.len_utf8();
            if width(c) > 0 || c == '\n' {
                break;
            }
        }
        i
    }

    fn after(&self) -> usize {
        let mut chars = self.text[self.cursor..].chars();
        let Some(first) = chars.next() else { return self.cursor };
        let marks = chars.take_while(|c| width(*c) == 0 && *c != '\n');
        self.cursor + first.len_utf8() + marks.map(char::len_utf8).sum::<usize>()
    }

    fn word_before(&self) -> usize {
        let t = self.text[..self.cursor].trim_end();
        t.char_indices().rev().find(|(_, c)| c.is_whitespace()).map_or(0, |(i, c)| i + c.len_utf8())
    }

    fn word_after(&self) -> usize {
        let t = &self.text[self.cursor..];
        let skip = t.len() - t.trim_start().len();
        self.cursor + t[skip..].find(char::is_whitespace).map_or(t.len(), |i| skip + i)
    }

    pub fn left(&mut self, word: bool) {
        self.cursor = if word { self.word_before() } else { self.before() };
    }

    pub fn right(&mut self, word: bool) {
        self.cursor = if word { self.word_after() } else { self.after() };
    }

    pub fn home(&mut self) {
        self.cursor = self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1);
    }

    pub fn end(&mut self) {
        let rest = &self.text[self.cursor..];
        self.cursor += rest.find('\n').unwrap_or(rest.len());
    }

    pub fn backspace(&mut self, word: bool) {
        let from = if word { self.word_before() } else { self.before() };
        self.text.drain(from..self.cursor);
        self.cursor = from;
    }

    pub fn delete(&mut self) {
        let to = self.after();
        self.text.drain(self.cursor..to);
    }

    pub fn delete_to_start(&mut self) {
        let end = self.cursor;
        self.home();
        self.text.drain(self.cursor..end);
    }

    /// Up in the text; from its first line, back in the history.
    pub fn up(&mut self) {
        let start = self.text[..self.cursor].rfind('\n');
        if let Some(start) = start {
            let column = self.text[start + 1..self.cursor].chars().count();
            self.cursor = start;
            self.home();
            self.go_to_column(column);
            return;
        }
        let i = self.at.as_ref().map_or(self.history.len(), |a| a.0);
        if i > 0 {
            let draft = match self.at.take() {
                Some((_, d)) => d,
                None => self.text.clone(),
            };
            self.at = Some((i - 1, draft));
            self.set(self.history[i - 1].clone());
        }
    }

    pub fn down(&mut self) {
        let start = self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1);
        if let Some(end) = self.text[self.cursor..].find('\n') {
            let column = self.text[start..self.cursor].chars().count();
            self.cursor += end + 1;
            self.go_to_column(column);
        } else if let Some((i, draft)) = self.at.take() {
            if i + 1 < self.history.len() {
                self.at = Some((i + 1, draft));
                self.set(self.history[i + 1].clone());
            } else {
                self.set(draft);
            }
        }
    }

    fn go_to_column(&mut self, column: usize) {
        let line = self.text[self.cursor..].split('\n').next().unwrap_or_default();
        self.cursor += line.char_indices().nth(column).map_or(line.len(), |(i, _)| i);
    }

    /// The text as lines of at most `max` columns, and where the cursor is (line, column).
    pub fn lines(&self, max: usize) -> (Vec<String>, (usize, usize)) {
        let max = max.max(2);
        let (mut lines, mut at) = (vec![String::new()], (0, 0));
        let mut used = 0;
        for (i, c) in self.text.char_indices() {
            if c != '\n' && used + width(c) > max {
                lines.push(String::new());
                used = 0;
            }
            if i == self.cursor {
                at = (lines.len() - 1, used);
            }
            if c == '\n' {
                lines.push(String::new());
                used = 0;
            } else if let Some(l) = lines.last_mut() {
                l.push(c);
                used += width(c);
            }
        }
        if self.cursor == self.text.len() {
            if used == max {
                lines.push(String::new());
                used = 0;
            }
            at = (lines.len() - 1, used);
        }
        (lines, at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_and_remembers() {
        let mut i = Input::default();
        i.insert("one two\r\nthree\x1b");
        assert_eq!(i.text, "one two\nthree");
        i.up();
        i.backspace(true);
        assert_eq!(i.text, "wo\nthree".replace("wo", "one wo"));
        i.set("e\u{301}".into());
        i.backspace(false);
        assert_eq!(i.text, "");
        i.insert("first");
        i.take();
        i.insert("draft");
        i.up();
        assert_eq!(i.text, "first");
        i.up();
        i.down();
        assert_eq!(i.text, "draft");
    }

    #[test]
    fn random_keys_never_break_it() {
        let mut seed = 3u32;
        let mut i = Input::default();
        for _ in 0..60_000 {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            match (seed >> 16) % 16 {
                0 => i.left(false),
                1 => i.left(true),
                2 => i.right(false),
                3 => i.right(true),
                4 => i.up(),
                5 => i.down(),
                6 => i.backspace(false),
                7 => i.backspace(true),
                8 => i.delete(),
                9 => i.home(),
                10 => i.end(),
                11 if seed >> 24 < 20 => drop(i.take()),
                12 => i.insert("नि\u{94d}日 "),
                13 => i.insert("\n"),
                _ => i.insert("a b"),
            }
            assert!(i.text.is_char_boundary(i.cursor));
            let (lines, at) = i.lines((seed >> 20) as usize % 12);
            assert!(at.0 < lines.len());
            assert_eq!(lines.concat(), i.text.replace('\n', ""));
        }
    }
}
