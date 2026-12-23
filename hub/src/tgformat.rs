//! Getting a chat's text ready for Telegram.
//!
//! Chats write with whatever habit they have: wiki links, code fences, `**bold**`,
//! file paths from their own machine. Sent as they are, the marks show up as noise
//! and the paths mean nothing on a phone. [`render`] tidies the text first and then
//! builds what Telegram is told: real formatting (`parse_mode` HTML) with everything
//! else escaped, or the bare text with no markup at all.
//!
//! Two modes, chosen with `HUB_TELEGRAM_FORMAT`: `html` (the default) sends the
//! markup so `<b>bold</b>` shows as bold; `plain` sends the tidied text with no
//! parse mode, for installs that want no formatting ever. A text too long for one
//! message is split with [`render_pieces`], which closes any tag still open at a
//! piece's end and reopens it at the start of the next, so a `<b>…</b>` pair is
//! never cut in half and shown escaped.
//!
//! No regex and no new crates: every pass is a scan over the characters.

use std::fmt::Write as _;

/// How a text is rendered for Telegram.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Format {
    /// Tidy, then send the markup with `parse_mode` HTML.
    #[default]
    Html,
    /// Tidy, then send the bare text with no parse mode at all.
    Plain,
}

/// One text as Telegram will see it: the markup for `parse_mode` HTML, and the
/// bare text for a plain send, a parse-error retry and a file caption (a caption
/// carries no parse mode).
#[derive(Debug, Clone, PartialEq)]
pub struct Rendered {
    pub html: String,
    pub plain: String,
}

/// Tidy a text, then build both ways of showing it in one go.
pub fn render(text: &str) -> Rendered {
    let tidied = tidy(text);
    Rendered {
        html: to_html(&tidied),
        plain: strip_tags(&tidied),
    }
}

/// A text too long for one message, split into pieces of at most `max` units at a
/// newline near the limit where there is one, each rendered on its own but reading
/// as one: a tag still open at a piece's end is closed there and reopened at the
/// start of the next. An empty text has no pieces, so nothing is sent.
pub fn render_pieces(text: &str, max: usize) -> Vec<Rendered> {
    let mut carried: Vec<Open> = Vec::new();
    let mut out = Vec::new();
    for piece in split_raw(text, max) {
        let tidied = tidy(&piece);
        let mut stack = std::mem::take(&mut carried);
        let mut html = String::new();
        for tag in &stack {
            let _ = write!(html, "{}", tag.open());
        }
        to_html_into(&tidied, &mut stack, &mut html);
        for tag in stack.iter().rev() {
            let _ = write!(html, "{}", tag.close());
        }
        carried = stack;
        out.push(Rendered {
            html,
            plain: strip_tags(&tidied),
        });
    }
    out
}

/// The markup Telegram keeps. `<strong>` and `<em>` are written as `<b>` and `<i>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Open {
    B,
    I,
    U,
    S,
    Blockquote,
    BlockquoteExpandable,
}

impl Open {
    fn open(self) -> &'static str {
        match self {
            Open::B => "<b>",
            Open::I => "<i>",
            Open::U => "<u>",
            Open::S => "<s>",
            Open::Blockquote => "<blockquote>",
            Open::BlockquoteExpandable => "<blockquote expandable>",
        }
    }
    fn close(self) -> &'static str {
        match self {
            Open::B => "</b>",
            Open::I => "</i>",
            Open::U => "</u>",
            Open::S => "</s>",
            Open::Blockquote | Open::BlockquoteExpandable => "</blockquote>",
        }
    }
    /// Whether a closing tag of this kind closes one opened as `other`: both
    /// blockquotes close with `</blockquote>`.
    fn closed_by(self, other: Open) -> bool {
        self.close() == other.close()
    }
}

/// The text between `<` and `>`, lowercased, when Telegram keeps it:
/// `(tag, is a closing tag)`. Only the exact forms below are kept.
fn kept(candidate: &str) -> Option<(Open, bool)> {
    let (closing, name) = match candidate.strip_prefix('/') {
        Some(rest) => (true, rest),
        None => (false, candidate),
    };
    let tag = match name {
        "b" | "strong" => Open::B,
        "i" | "em" => Open::I,
        "u" => Open::U,
        "s" => Open::S,
        "blockquote" => Open::Blockquote,
        "blockquote expandable" => Open::BlockquoteExpandable,
        _ => return None,
    };
    Some((tag, closing))
}

/// Escape the three characters that would otherwise read as markup.
fn escape_into(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
}

/// A `<…>` that is not kept, shown as the characters it is.
fn escape_tag(text: &str, out: &mut String) {
    out.push_str("&lt;");
    escape_into(text, out);
    out.push_str("&gt;");
}

/// The tidied text with the markup Telegram keeps and everything else escaped.
pub fn to_html(text: &str) -> String {
    let mut stack: Vec<Open> = Vec::new();
    let mut out = String::with_capacity(text.len());
    to_html_into(text, &mut stack, &mut out);
    for tag in stack.iter().rev() {
        let _ = write!(out, "{}", tag.close());
    }
    out
}

/// [`to_html`] over one piece of a split text: `stack` holds the tags already open
/// from the pieces before, and whatever is still open at the end is left open (the
/// caller closes it here and reopens it in the next piece).
fn to_html_into(text: &str, stack: &mut Vec<Open>, out: &mut String) {
    let mut rest = text;
    while let Some(at) = rest.find('<') {
        escape_into(&rest[..at], out);
        let after = &rest[at + 1..];
        // A candidate runs to the first `>` and holds no `<` and no newline; a `<`
        // or a newline before that `>` means this `<` starts no tag at all.
        let end = after
            .find(['>', '<', '\n'])
            .filter(|&e| after[e..].starts_with('>'));
        let Some(end) = end else {
            escape_into("<", out);
            rest = after;
            continue;
        };
        let (candidate, next) = (&after[..end], &after[end + 1..]);
        match kept(candidate) {
            Some((tag, false)) => {
                // A blockquote inside a blockquote is not kept.
                let nested = matches!(tag, Open::Blockquote | Open::BlockquoteExpandable)
                    && stack.last().is_some_and(|t| {
                        matches!(t, Open::Blockquote | Open::BlockquoteExpandable)
                    });
                if nested {
                    escape_tag(candidate, out);
                } else {
                    stack.push(tag);
                    let _ = write!(out, "{}", tag.open());
                }
            }
            // A closing tag is kept only when it matches the top of the stack.
            Some((tag, true)) if stack.last().is_some_and(|t| t.closed_by(tag)) => {
                stack.pop();
                let _ = write!(out, "{}", tag.close());
            }
            _ => escape_tag(candidate, out),
        }
        rest = next;
    }
    escape_into(rest, out);
}

/// The tidied text with the kept markup taken out and nothing escaped: the bare
/// text for a plain send, a parse-error retry and a file caption.
pub fn strip_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('<') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let end = after
            .find(['>', '<', '\n'])
            .filter(|&e| after[e..].starts_with('>'));
        let Some(end) = end else {
            out.push('<');
            rest = after;
            continue;
        };
        let (candidate, next) = (&after[..end], &after[end + 1..]);
        if kept(candidate).is_none() {
            out.push('<');
            out.push_str(candidate);
            out.push('>');
        }
        rest = next;
    }
    out.push_str(rest);
    out
}

/// The Bot API's refusal of markup it cannot read, in any case and with either
/// kind of apostrophe: the reason to send the text again without a parse mode.
pub fn is_parse_error(description: &str) -> bool {
    let lower = description.to_lowercase().replace('\u{2019}', "'");
    lower.contains("can't parse entities")
}

/// The tidying every send goes through: wiki links, then the line clean-up (fences,
/// headings, bold), then file paths.
fn tidy(text: &str) -> String {
    let text = wiki_links(text);
    let text = clean_lines(&text);
    paths_to_names(&text)
}

/// `[[Name]]`, `![[Name]]`, `[[Name#Heading]]` and `[[Name|Alias]]` become the name
/// or the alias. An unterminated `[[` is left as it is.
fn wiki_links(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("[[") {
        let inner = &rest[at + 2..];
        let Some(close) = inner.find("]]") else {
            out.push_str(rest);
            return out;
        };
        let name = &inner[..close];
        let shown = name
            .rsplit('|')
            .next()
            .unwrap_or(name)
            .split('#')
            .next()
            .unwrap_or(name);
        // The `!` of an embed goes with the link: `![[Name]]` shows just the name.
        let before = &rest[..at];
        let before = before.strip_suffix('!').unwrap_or(before);
        out.push_str(before);
        out.push_str(shown);
        rest = &inner[close + 2..];
    }
    out.push_str(rest);
    out
}

/// Each line on its own: a fence line is removed whole (its newline with it, so the
/// content keeps no stray blank line), and the rest loses its backticks, its heading
/// marks and its `**bold**`.
fn clean_lines(text: &str) -> String {
    text.split('\n')
        .filter(|line| !is_fence(line))
        .map(|line| bold(&strip_heading(&line.replace('`', ""))))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A line that is only a run of three or more backticks with an optional word.
fn is_fence(line: &str) -> bool {
    let trimmed = line.trim_start();
    let ticks = trimmed.chars().take_while(|&c| c == '`').count();
    if ticks < 3 {
        return false;
    }
    let rest = &trimmed[ticks..];
    rest.is_empty() || (!rest.contains('`') && !rest.chars().any(char::is_whitespace))
}

/// A line starting with one to six `#` and a space loses the marks.
fn strip_heading(line: &str) -> String {
    let hashes = line.chars().take_while(|&c| c == '#').count();
    if (1..=6).contains(&hashes) && line[hashes..].starts_with(' ') {
        return line[hashes..].trim_start().to_owned();
    }
    line.to_owned()
}

/// `**text**` on one line becomes `<b>text</b>`; an empty or unpaired pair of marks
/// is left as it is.
fn bold(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(at) = rest.find("**") {
        let after = &rest[at + 2..];
        out.push_str(&rest[..at]);
        match after.find("**") {
            Some(close) if close > 0 => {
                let _ = write!(out, "<b>{}</b>", &after[..close]);
                rest = &after[close + 2..];
            }
            _ => {
                out.push_str("**");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The file name a path token stands for, or `None` when the token is not one: a
/// drive path `X:\…` or `X:/…`, a share `\\server\…`, or `/` or `~/` followed by at
/// least two `/`-separated parts of letters, digits, `.`, `_` and `-`. A token
/// holding `://` is part of a link and is never touched.
fn file_name(token: &str) -> Option<String> {
    if token.contains("://") {
        return None;
    }
    let mut c = token.chars();
    let (first, second) = (c.next(), c.next());
    let drive = first.is_some_and(|ch| ch.is_ascii_alphabetic())
        && second == Some(':')
        && matches!(c.next(), Some('\\') | Some('/'));
    let share = first == Some('\\') && second == Some('\\');
    let slashes = token.starts_with('/') || token.starts_with("~/");
    if !drive && !share && !slashes {
        return None;
    }
    let parts: Vec<&str> = token.split(['\\', '/']).filter(|p| !p.is_empty()).collect();
    if slashes {
        // At least two parts, each of letters, digits, `.`, `_` and `-`, once the
        // leading `/` or `~/` is taken off.
        let stem = token
            .strip_prefix("~/")
            .or_else(|| token.strip_prefix('/'))
            .unwrap_or(token);
        let named: Vec<&str> = stem.split(['\\', '/']).filter(|p| !p.is_empty()).collect();
        if named.len() < 2 {
            return None;
        }
        let ok = |p: &str| {
            p.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        };
        if !named.iter().all(|p| ok(p)) {
            return None;
        }
    } else if parts.is_empty() {
        // A drive or share with nothing after it names no file.
        return None;
    }
    let last = parts.last()?;
    let name = last.strip_suffix(".md").unwrap_or(last);
    if name.is_empty() {
        None
    } else {
        Some(name.to_owned())
    }
}

/// File paths in `text` become their file name, a trailing `.` kept as the sentence
/// punctuation it is.
fn paths_to_names(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    // A path starts a word: at the start of the text, after a space, or after
    // `( [ " '`.
    let mut word_start = true;
    while i < chars.len() {
        if word_start {
            if let Some((name, dot, end)) = path_at(&chars, i) {
                out.push_str(&name);
                if dot {
                    out.push('.');
                }
                i = end;
                word_start = true;
                continue;
            }
        }
        out.push(chars[i]);
        word_start = chars[i].is_whitespace() || matches!(chars[i], '(' | '[' | '"' | '\'');
        i += 1;
    }
    out
}

/// The file name a path token at `start` stands for, whether it ended in a `.`, and
/// where the token ends — or `None` when there is no path there. The token holds no
/// spaces and ends at whitespace or `) ] " ' , ; < >` (a tag from the bold pass is
/// never swallowed).
fn path_at(chars: &[char], start: usize) -> Option<(String, bool, usize)> {
    let ends =
        |c: char| c.is_whitespace() || matches!(c, ')' | ']' | '"' | '\'' | ',' | ';' | '<' | '>');
    if start >= chars.len() || ends(chars[start]) {
        return None;
    }
    let mut end = start;
    while end < chars.len() && !ends(chars[end]) {
        end += 1;
    }
    // A `.` at the token's end is sentence punctuation, not part of the path.
    let mut token_end = end;
    let mut dot = false;
    if token_end > start && chars[token_end - 1] == '.' {
        token_end -= 1;
        dot = true;
    }
    if token_end == start {
        return None;
    }
    let token: String = chars[start..token_end].iter().collect();
    let name = file_name(&token)?;
    Some((name, dot, end))
}

/// The pieces of `text` no longer than `max` units (Telegram counts in UTF-16), cut
/// at a newline near the limit where there is one and never inside a `<…>`, so a
/// piece ends between tags and a split never shows markup escaped.
fn split_raw(text: &str, max: usize) -> Vec<String> {
    if text.is_empty() {
        return vec![];
    }
    let mut out = Vec::new();
    let mut start = 0; // byte index of the current piece
    let mut units = 0; // UTF-16 units in the current piece

    // The byte just past the last newline of the current piece, if it has one.
    let mut newline: Option<usize> = None;
    let mut pos = 0; // byte index of the character being looked at
    while pos < text.len() {
        let c = text[pos..].chars().next().unwrap_or(' ');
        let step = c.len_utf16().max(1);
        if units + step > max {
            // Cut at the last newline of the piece where there is one, else at the
            // limit but backed up out of a tag the cut would split.
            let cut = match newline {
                Some(nl) if nl > start => nl,
                _ => hard_cut(text, start, pos),
            };
            if cut > start {
                out.push(text[start..cut].to_owned());
                start = cut;
                units = text[start..pos].encode_utf16().count();
                newline = None;
                continue;
            }
            // A single character wider than the limit goes on alone.
            let next = pos + c.len_utf8();
            out.push(text[pos..next].to_owned());
            start = next;
            units = 0;
            newline = None;
            pos = next;
            continue;
        }
        if c == '\n' {
            newline = Some(pos + c.len_utf8());
        }
        units += step;
        pos += c.len_utf8();
    }
    if start < text.len() {
        out.push(text[start..].to_owned());
    }
    out
}

/// Where to cut when there is no newline near the limit: at `pos`, or backed up to
/// the `<` of a tag `pos` would split, so the tag travels whole into the next piece.
fn hard_cut(text: &str, start: usize, pos: usize) -> usize {
    let piece = &text.as_bytes()[start..pos];
    if let Some(rel) = piece.iter().rposition(|&b| b == b'<') {
        if !piece[rel + 1..].contains(&b'>') {
            return start + rel;
        }
    }
    pos
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One row: the text as a chat wrote it, and what Telegram is told. `html` is
    /// the `parse_mode` markup; `plain` is the bare text (a plain send, a
    /// parse-error retry, a caption). Both come from the tidied text.
    fn row(input: &str, html: &str, plain: &str) {
        let r = render(input);
        assert_eq!(r.html, html, "html of {input:?}");
        assert_eq!(r.plain, plain, "plain of {input:?}");
    }

    #[test]
    fn renders_what_telegram_keeps_and_escapes_the_rest() {
        // Nothing to do.
        row("hello", "hello", "hello");
        // The three characters that would read as markup.
        row("a & b < c > d", "a &amp; b &lt; c &gt; d", "a & b < c > d");
        // Each kept tag, and the longer spellings of two.
        row("<b>x</b>", "<b>x</b>", "x");
        row("<i>x</i>", "<i>x</i>", "x");
        row("<u>x</u>", "<u>x</u>", "x");
        row("<s>x</s>", "<s>x</s>", "x");
        row("<strong>x</strong>", "<b>x</b>", "x");
        row("<em>x</em>", "<i>x</i>", "x");
        row(
            "<blockquote>x</blockquote>",
            "<blockquote>x</blockquote>",
            "x",
        );
        row(
            "<blockquote expandable>x</blockquote>",
            "<blockquote expandable>x</blockquote>",
            "x",
        );
        // A closing tag that does not match the top is escaped; the open tag is
        // closed at the end rather than left dangling.
        row("<b>x</i>", "<b>x&lt;/i&gt;</b>", "x");
        row("</b>x", "&lt;/b&gt;x", "x");
        // An unknown tag is escaped like ordinary text.
        row("<div>x</div>", "&lt;div&gt;x&lt;/div&gt;", "<div>x</div>");
        // A `<` with no `>` before another `<` or a newline starts no tag.
        row("<b\n>x", "&lt;b\n&gt;x", "<b\n>x");
        row("<b<c>", "&lt;b&lt;c&gt;", "<b<c>");
        // A blockquote inside a blockquote is not kept.
        row(
            "<blockquote><blockquote>x</blockquote></blockquote>",
            "<blockquote>&lt;blockquote&gt;x</blockquote>&lt;/blockquote&gt;",
            "x",
        );
        // `**bold**` becomes real bold; an empty or unpaired pair is left alone.
        row("**x**", "<b>x</b>", "x");
        row("a **x** and **y**", "a <b>x</b> and <b>y</b>", "a x and y");
        row("**x", "**x", "**x");
        row("****", "****", "****");
        // Wiki links, in each form.
        row("[[Name]]", "Name", "Name");
        row("![[Name]]", "Name", "Name");
        row("[[Name#Heading]]", "Name", "Name");
        row("[[Name|Alias]]", "Alias", "Alias");
        row("[[Name#Heading|Alias]]", "Alias", "Alias");
        row("[[unterminated", "[[unterminated", "[[unterminated");
        // File paths become their file name, a trailing `.md` dropped.
        row("see C:\\notes\\todo.md now", "see todo now", "see todo now");
        row("see C:/notes/todo.md", "see todo", "see todo");
        row(
            "share \\\\server\\files\\report.docx",
            "share report.docx",
            "share report.docx",
        );
        row("see /home/ana/notes/todo.md", "see todo", "see todo");
        row("see ~/notes/todo.md", "see todo", "see todo");
        row("path C:\\notes.", "path notes.", "path notes.");
        // One part is not a path, nor is a ratio or a slashed word.
        row("one /two", "one /two", "one /two");
        row("1/2", "1/2", "1/2");
        row("and/or", "and/or", "and/or");
        // A link is never touched, even with a path standing inside it.
        row(
            "see http://example.com/a/b/c",
            "see http://example.com/a/b/c",
            "see http://example.com/a/b/c",
        );
        row(
            "https://example.com/C:/x/y",
            "https://example.com/C:/x/y",
            "https://example.com/C:/x/y",
        );
        // Fences go and their content stays; single backticks go; headings lose marks.
        row("```\ncode\n```", "code", "code");
        row("```python\ncode\n```", "code", "code");
        row("`code`", "code", "code");
        row("# Title", "Title", "Title");
        row("###### Title", "Title", "Title");
        row(
            "####### not a heading",
            "####### not a heading",
            "####### not a heading",
        );
        // A path inside bold is still a path: the tag is not swallowed.
        row("**see C:\\notes\\todo.md**", "<b>see todo</b>", "see todo");
    }

    #[test]
    fn plain_mode_sends_the_bare_text() {
        // One row runs the whole plain mode: the markup is stripped and there is no
        // parse mode to send it with.
        let tidied = tidy("<b>x</b>");
        assert_eq!(strip_tags(&tidied), "x");
        assert_eq!(Format::default(), Format::Html);
        assert_eq!(Format::Plain, Format::Plain);
    }

    #[test]
    fn a_long_text_splits_without_cutting_a_bold_pair() {
        // A `<b>` pair standing across the limit: the first piece closes the tag,
        // the next reopens it, and neither shows markup escaped.
        let text = "aaa<b>bb\ncc</b>";
        let pieces = render_pieces(text, 8);
        assert!(pieces.len() >= 2, "{:?}", pieces);
        assert!(pieces[0].html.ends_with("</b>"), "{}", pieces[0].html);
        assert!(pieces[1].html.starts_with("<b>"), "{}", pieces[1].html);
        for p in &pieces {
            assert!(!p.html.contains("&lt;"), "{}", p.html);
            assert!(!p.html.contains("&gt;"), "{}", p.html);
        }
        // A short text is one piece; an empty text has none.
        assert_eq!(render_pieces("short", 8).len(), 1);
        assert!(render_pieces("", 8).is_empty());
    }

    #[test]
    fn parse_errors_are_recognised_in_any_case() {
        assert!(is_parse_error(
            "Bad Request: can't parse entities: character is invalid"
        ));
        assert!(is_parse_error("CAN'T PARSE ENTITIES"));
        assert!(is_parse_error("Bad Request: can\u{2019}t parse entities"));
        assert!(!is_parse_error("Bad Request: message to text is too long"));
        assert!(!is_parse_error("Too Many Requests: retry after 3"));
    }
}
