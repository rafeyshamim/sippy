//! Styled text, broken into lines of a given width.

use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use unicode_width::UnicodeWidthChar;

pub const DIM: Style = Style::new().fg(Color::DarkGray);
pub const CODE: Style = Style::new().fg(Color::Cyan);

/// Breaks between words, or inside a word that is longer than a line. Lines after the
/// first start with `indent` spaces.
pub fn wrap(parts: &[(String, Style)], width: usize, indent: usize, out: &mut Vec<Line<'static>>) {
    let width = width.max(4);
    let indent = indent.min(width / 2);
    // Every character with its style and width.
    let cells: Vec<(char, Style, usize)> = parts
        .iter()
        .flat_map(|(t, s)| t.chars().map(|c| (c, *s, c.width().unwrap_or(0))))
        .collect();
    let mut start = 0;
    let mut first = true;
    while first || start < cells.len() {
        let room = if first { width } else { width - indent };
        let (mut end, mut used, mut space) = (start, 0, None);
        while end < cells.len() && used + cells[end].2 <= room {
            used += cells[end].2;
            if cells[end].0 == ' ' {
                space = Some(end);
            }
            end += 1;
        }
        let mut next = end;
        if end < cells.len() {
            if cells[end].0 == ' ' {
                next = end + 1;
            } else if let Some(s) = space.filter(|s| *s > start) {
                (end, next) = (s, s + 1);
            } else if end == start {
                // One character wider than the whole line.
                (end, next) = (start + 1, start + 1);
            }
        }
        let mut spans: Vec<Span<'static>> = Vec::new();
        if !first && indent > 0 {
            spans.push(Span::raw(" ".repeat(indent)));
        }
        let mut run = String::new();
        for i in start..end {
            run.push(cells[i].0);
            if i + 1 == end || cells[i + 1].1 != cells[i].1 {
                spans.push(Span::styled(std::mem::take(&mut run), cells[i].1));
            }
        }
        out.push(Line::from(spans));
        start = next;
        first = false;
    }
}

pub fn plain(text: &str, style: Style, width: usize, out: &mut Vec<Line<'static>>) {
    for l in text.lines() {
        wrap(&[(l.replace('\t', "    "), style)], width, 0, out);
    }
}

/// `code` and **bold** inside one line.
fn inline(text: &str, base: Style) -> Vec<(String, Style)> {
    let mut parts = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(['`', '*']) {
        let mark = if rest[at..].starts_with('`') { "`" } else { "**" };
        let inner = rest[at..].strip_prefix(mark).and_then(|r| r.find(mark).map(|e| &r[..e]));
        let Some(inner) = inner.filter(|i| !i.is_empty()) else {
            let end = at + if rest[at..].starts_with("**") { 2 } else { 1 };
            parts.push((rest[..end].to_owned(), base));
            rest = &rest[end..];
            continue;
        };
        parts.push((rest[..at].to_owned(), base));
        let style = if mark == "`" { base.patch(CODE) } else { base.add_modifier(Modifier::BOLD) };
        parts.push((inner.to_owned(), style));
        rest = &rest[at + 2 * mark.len() + inner.len()..];
    }
    parts.push((rest.to_owned(), base));
    parts
}

/// The small part of Markdown that agents use in a chat.
pub fn markdown(text: &str, width: usize, out: &mut Vec<Line<'static>>) {
    let mut code = false;
    for l in text.lines() {
        let l = l.replace('\t', "    ");
        let bare = l.trim_start();
        if bare.starts_with("```") {
            code = !code;
        } else if code {
            wrap(&[(format!("  {l}"), CODE)], width, 2, out);
        } else if bare.starts_with('#') && bare.trim_start_matches('#').starts_with(' ') {
            let title = bare.trim_start_matches('#').trim();
            wrap(&inline(title, Style::new().add_modifier(Modifier::BOLD)), width, 0, out);
        } else {
            let pad = l.len() - bare.len();
            let list = bare.starts_with("- ") || bare.starts_with("* ");
            let l = if list { format!("{}• {}", &l[..pad], &bare[2..]) } else { l };
            wrap(&inline(&l, Style::new()), width, if list { pad + 2 } else { pad }, out);
        }
    }
}

pub fn diff(text: &str, width: usize, out: &mut Vec<Line<'static>>) {
    for l in text.lines() {
        let style = match l.as_bytes().first() {
            _ if l.starts_with("+++") || l.starts_with("---") || l.starts_with("diff ") => {
                Style::new().add_modifier(Modifier::BOLD)
            }
            Some(b'+') => Style::new().fg(Color::Green),
            Some(b'-') => Style::new().fg(Color::Red),
            Some(b'@') => Style::new().fg(Color::Cyan),
            _ => Style::new(),
        };
        wrap(&[(l.replace('\t', "    "), style)], width, 0, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect()).collect()
    }

    fn md(t: &str, w: usize) -> Vec<String> {
        let mut out = Vec::new();
        markdown(t, w, &mut out);
        text(&out)
    }

    #[test]
    fn breaks_lines_at_words() {
        assert_eq!(md("one two three", 7), ["one two", "three"]);
        assert_eq!(md("- one two three", 8), ["• one", "  two", "  three"]);
        assert_eq!(md("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(md("日本語です", 4), ["日本", "語で", "す"]);
        assert_eq!(md("a\n\nb", 9), ["a", "", "b"]);
    }

    #[test]
    fn knows_a_little_markdown() {
        assert_eq!(
            md("## Head\n```rust\nlet a = `b`;\n```\n**x** `y` * 2 ** 3", 40),
            ["Head", "  let a = `b`;", "x y * 2 ** 3"]
        );
        assert_eq!(md("a `b", 40), ["a `b"]);
        assert_eq!(md("#hashtag ****", 40), ["#hashtag ****"]);
    }

    /// Nothing gets lost, whatever the text and the width.
    #[test]
    fn keeps_every_character() {
        let mut seed = 7u32;
        let pool: Vec<char> = "ab `*#-\t日नि\u{94d}é👩\u{200d}💻 \n".chars().collect();
        for _ in 0..3000 {
            let mut next = |n: usize| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                (seed >> 16) as usize % n
            };
            let t: String = (0..next(40)).map(|_| pool[next(pool.len())]).collect();
            let width = next(30);
            let mut out = Vec::new();
            plain(&t, DIM, width, &mut out);
            let got: String = text(&out).concat().chars().filter(|c| *c != ' ').collect();
            let want: String = t.chars().filter(|c| !c.is_whitespace()).collect();
            assert_eq!(got, want);
            assert!(out.iter().all(|l| l.width() <= width.max(4)), "{t:?} {width}");
            markdown(&t, width, &mut out);
            diff(&t, width, &mut out);
        }
    }
}
