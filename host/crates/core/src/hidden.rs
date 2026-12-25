//! Characters that change how text reads without showing: direction overrides and isolates,
//! zero-width and invisible formatting, and filler characters. A label or shortcut an agent sets
//! must not carry them, since they let one string read as another.
//!
//! This is the one definition; callers that screen text for display names, shortcuts and labels
//! use it so the list stays the same everywhere.

/// True for a character that is invisible or reorders the text around it.
pub fn is_hidden_char(c: char) -> bool {
    matches!(
        c as u32,
        0x00AD // soft hyphen
        | 0x061C // Arabic letter mark
        | 0x115F | 0x1160 // Hangul fillers
        | 0x180E // Mongolian vowel separator
        | 0x200B..=0x200F // zero-width space, joiners, direction marks
        | 0x2028..=0x202E // line and paragraph separators, embeddings and overrides
        | 0x2060..=0x206F // word joiner, invisible operators, isolates, deprecated formatting
        | 0x3164 | 0xFFA0 // Hangul fillers
        | 0xFEFF // zero-width no-break space
        | 0xFFF9..=0xFFFB // interlinear annotation
        | 0xE0000..=0xE007F // tag characters
    )
}

/// Pictographs that emoji sequences join: the emoji blocks and the older symbols drawn as emoji
/// (an approximation of Unicode's Extended_Pictographic, generous on purpose: it only decides
/// whether a joiner between two of them is part of one emoji).
fn is_pictograph(c: char) -> bool {
    matches!(
        c as u32,
        0x00A9 | 0x00AE | 0x203C | 0x2049 | 0x2122 | 0x2139
        | 0x2194..=0x21AA
        | 0x2300..=0x23FF
        | 0x24C2
        | 0x25AA..=0x25FE
        | 0x2600..=0x27BF
        | 0x2934 | 0x2935
        | 0x2B00..=0x2BFF
        | 0x3030 | 0x303D | 0x3297 | 0x3299
        | 0x1F000..=0x1FAFF
    )
}

/// True for the characters that only dress the emoji before them (variation selectors).
fn is_emoji_dress(c: char) -> bool {
    matches!(c as u32, 0xFE0E | 0xFE0F)
}

/// Whether the character at `i` hides something, read in its sequence: a zero-width joiner
/// between two pictographs (`👩‍💻`) and the tag characters of a subdivision flag (`🏴` + tags +
/// cancel tag) are parts of one emoji, not hidden text.
fn hidden_at(chars: &[char], i: usize) -> bool {
    let c = chars[i];
    if !is_hidden_char(c) {
        return false;
    }
    let tag = |c: char| (0xE0020..=0xE007F).contains(&(c as u32));
    if c == '\u{200D}' {
        let before = chars[..i].iter().rev().find(|c| !is_emoji_dress(**c));
        let after = chars.get(i + 1);
        return !(before.is_some_and(|c| is_pictograph(*c))
            && after.is_some_and(|c| is_pictograph(*c)));
    }
    if tag(c) {
        let start = chars[..i].iter().rposition(|c| !tag(*c));
        let end = chars[i..]
            .iter()
            .position(|c| !tag(*c))
            .map_or(chars.len(), |n| i + n);
        let flag = start.is_some_and(|s| chars[s] == '\u{1F3F4}');
        let cancelled = chars[end - 1] == '\u{E007F}';
        return !(flag && cancelled && end - start.unwrap_or(0) > 2);
    }
    true
}

/// True when `s` holds a hidden character outside an emoji sequence (see [`hidden_at`]).
pub fn hides(s: &str) -> bool {
    let chars: Vec<char> = s.chars().collect();
    (0..chars.len()).any(|i| hidden_at(&chars, i))
}

/// True when `s` has a control character or a hidden one.
pub fn has_hidden(s: &str) -> bool {
    s.chars().any(char::is_control) || hides(s)
}

/// Where a JSON value holds an invisible or direction-changing character, as a path like `a.b[2]`,
/// or `None` when it is clean. Object keys are screened too: a key is a label as much as a value
/// is. Line breaks and tabs pass, since a setting may hold a multi-line prompt.
pub fn find_hidden(v: &serde_json::Value) -> Option<String> {
    fn walk(v: &serde_json::Value, at: &mut String) -> bool {
        match v {
            serde_json::Value::String(s) => hides(s),
            serde_json::Value::Array(a) => a.iter().enumerate().any(|(i, x)| {
                let n = at.len();
                at.push_str(&format!("[{i}]"));
                let hit = walk(x, at);
                if !hit {
                    at.truncate(n);
                }
                hit
            }),
            serde_json::Value::Object(m) => m.iter().any(|(k, x)| {
                let n = at.len();
                if !at.is_empty() {
                    at.push('.');
                }
                at.extend(k.chars().filter(|c| !c.is_control() && !is_hidden_char(*c)));
                if hides(k) || walk(x, at) {
                    return true;
                }
                at.truncate(n);
                false
            }),
            _ => false,
        }
    }
    let mut at = String::new();
    walk(v, &mut at).then_some(at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::{Path, PathBuf};

    #[test]
    fn hidden_characters_are_found_in_text_and_in_json() {
        for bad in [
            "a\u{202e}b",
            "a\u{200b}b",
            "a\u{2066}b\u{2069}",
            "a\u{feff}",
            "a\u{ad}b",
            "tab\there",
            "a\u{e0041}b",
        ] {
            assert!(has_hidden(bad), "{bad:?}");
        }
        for ok in [
            "Ctrl+K",
            "Shortcut: ñ ü 日本語",
            "plain label",
            "🙂",
            "👩\u{200d}💻 Dev",
            "👩🏽\u{200d}💻",
            "❤\u{fe0f}\u{200d}🔥",
            "🏴\u{e0067}\u{e0062}\u{e0073}\u{e0063}\u{e0074}\u{e007f} Team",
        ] {
            assert!(!has_hidden(ok), "{ok:?}");
        }
        // A joiner or tag that is not part of one emoji still hides.
        for bad in [
            "a\u{200d}b",
            "👩\u{200d}",
            "\u{200d}💻",
            "🏴\u{e0067}\u{e0062}",
            "x\u{e0067}\u{e007f}",
        ] {
            assert!(has_hidden(bad), "{bad:?}");
        }
        assert_eq!(find_hidden(&json!({"a": ["x", {"b": "y"}], "n": 3})), None);
        assert_eq!(
            find_hidden(&json!({"prompt": "line one\nline two\t"})),
            None
        );
        assert_eq!(
            find_hidden(&json!({"a": ["x", {"b": "y\u{200f}"}]})).as_deref(),
            Some("a[1].b")
        );
        assert_eq!(
            find_hidden(&json!({"id\u{202e}": "ok"})).as_deref(),
            Some("id")
        );
    }

    /// A raw control byte makes a source file look binary, and a text search then skips it
    /// without a word. Written as an escape it means the same and stays findable.
    #[test]
    fn no_source_file_holds_a_raw_control_byte() {
        const SKIP: &[&str] = &["target", "node_modules", "dist", "gen", "out"];
        const TEXT: &[&str] = &[
            "rs", "ts", "tsx", "js", "mjs", "json", "md", "css", "html", "toml", "yml", "py",
            "ps1", "sh", "sql", "txt",
        ];
        fn walk(dir: &Path, seen: &mut usize, bad: &mut Vec<PathBuf>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let path = e.path();
                let name = e.file_name().to_string_lossy().into_owned();
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    if !SKIP.contains(&name.as_str()) && !name.starts_with('.') {
                        walk(&path, seen, bad);
                    }
                } else if path
                    .extension()
                    .is_some_and(|x| TEXT.contains(&x.to_string_lossy().as_ref()))
                {
                    *seen += 1;
                    let raw = |b: &u8| (*b < 32 && !b"\t\n\r".contains(b)) || *b == 127;
                    if std::fs::read(&path).unwrap().iter().any(raw) {
                        bad.push(path);
                    }
                }
            }
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let (mut seen, mut bad) = (0, Vec::new());
        for top in [
            "host", "ui", "worker", "helpers", "fakes", "checks", "hub", "tools",
        ] {
            walk(&root.join(top), &mut seen, &mut bad);
        }
        assert!(seen > 500, "the scan found too few files: wrong root?");
        assert!(bad.is_empty(), "raw control bytes in {bad:?}");
    }
}
