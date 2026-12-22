use serde_json::Value;

/// Removes what could change the terminal or disguise text: control characters
/// (including the start of escape sequences) and text-direction marks.
/// Agent output is untrusted: a web page or a file can end up in it.
pub fn clean(s: &str) -> String {
    s.chars().filter(|&c| c == '\n' || c == '\t' || !hidden(c)).collect()
}

/// The same on one line, at most `max` characters.
pub fn one_line(s: &str, max: usize) -> String {
    let mut out = String::new();
    let mut n = 0;
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            space = !out.is_empty();
            continue;
        }
        if hidden(c) {
            continue;
        }
        if n + 1 + usize::from(space) > max {
            out.push('…');
            break;
        }
        if std::mem::take(&mut space) {
            out.push(' ');
            n += 1;
        }
        out.push(c);
        n += 1;
    }
    out
}

fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
}

/// The part of a tool's input a person looks for first.
pub fn summarize(input: &Value) -> String {
    const KEYS: [&str; 9] = [
        "command",
        "file_path",
        "path",
        "url",
        "query",
        "pattern",
        "description",
        "reason",
        "prompt",
    ];
    let found = KEYS.iter().find_map(|k| match input.get(k)? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Array(a) => Some(a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
            .filter(|s| !s.is_empty()),
        _ => None,
    });
    let text = found.unwrap_or_else(|| match input {
        Value::Null => String::new(),
        Value::Object(o) if o.is_empty() => String::new(),
        other => other.to_string(),
    });
    one_line(&text, 160)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn clean_removes_escapes_and_direction_marks() {
        assert_eq!(clean("a\x1b[2Jb\r\n\tc\u{202e}d\u{9b}e"), "a[2Jb\n\tcde");
    }

    #[test]
    fn one_line_limits_and_joins() {
        assert_eq!(one_line("  a \n\n b\x07 ", 10), "a b");
        assert_eq!(one_line("abcdef", 3), "abc…");
        assert_eq!(one_line("abc", 3), "abc");
        assert_eq!(one_line("ab cd", 3), "ab…");
        assert_eq!(one_line("नमस्ते दुनिया", 100), "नमस्ते दुनिया");
    }

    #[test]
    fn summary_prefers_the_command() {
        assert_eq!(summarize(&json!({"description":"x","command":"rm -rf a"})), "rm -rf a");
        assert_eq!(summarize(&json!({"command":["git","push"]})), "git push");
        assert_eq!(summarize(&json!({})), "");
        assert_eq!(summarize(&json!({"n":1})), r#"{"n":1}"#);
    }
}
