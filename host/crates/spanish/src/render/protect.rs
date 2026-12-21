//! Keeping code, paths, links and numbers out of the translator's hands.
//!
//! Before a message goes to the translator each such piece is swapped for a placeholder
//! `⟦n⟧` (n from 1, in the order they appear). After the answer comes back every placeholder is
//! put back, so what the reader sees in a code block, a path or a link is byte for byte what was
//! written. An answer that loses, repeats or makes up a placeholder is refused ([`restore`]):
//! half-restored code is never shown.

use serde::{Deserialize, Serialize};

/// Opens a placeholder.
pub const OPEN: char = '⟦';
/// Closes a placeholder.
pub const CLOSE: char = '⟧';

/// What kind of text a placeholder stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpanKind {
    /// A fenced code block, on lines of its own.
    Fence,
    /// A table, on lines of its own.
    Table,
    /// Anything inside a line.
    Inline,
}

/// One protected piece of the original text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub text: String,
    pub kind: SpanKind,
}

impl Span {
    fn block(&self) -> bool {
        matches!(self.kind, SpanKind::Fence | SpanKind::Table)
    }
}

/// A text with its pieces taken out. `spans[n - 1]` is what `⟦n⟧` stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Protected {
    pub text: String,
    pub spans: Vec<Span>,
}

impl Protected {
    /// Characters of the text that are not placeholders.
    pub fn prose_chars(&self) -> usize {
        let mut n = 0;
        let mut inside = false;
        for c in self.text.chars() {
            match c {
                OPEN => inside = true,
                CLOSE => inside = false,
                _ if !inside => n += 1,
                _ => {}
            }
        }
        n
    }

    /// The share of the original text that was taken out (0 to 1).
    pub fn protected_share(&self, original_len: usize) -> f32 {
        if original_len == 0 {
            return 0.0;
        }
        let taken: usize = self.spans.iter().map(|s| s.text.len()).sum();
        (taken as f32 / original_len as f32).min(1.0)
    }

    pub fn count(&self, kind: SpanKind) -> usize {
        self.spans.iter().filter(|s| s.kind == kind).count()
    }
}

/// Why a rendering's placeholders cannot be put back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestoreError {
    /// A placeholder of the original is missing from the answer.
    Lost(usize),
    /// A placeholder appears more than once.
    Duplicated(usize),
    /// A placeholder the original never had.
    Invented(usize),
    /// A bracket of a placeholder with no whole placeholder around it.
    Mangled,
}

impl std::fmt::Display for RestoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RestoreError::Lost(n) => write!(f, "placeholder {n} was lost"),
            RestoreError::Duplicated(n) => write!(f, "placeholder {n} was repeated"),
            RestoreError::Invented(n) => write!(f, "placeholder {n} was made up"),
            RestoreError::Mangled => write!(f, "a placeholder was broken"),
        }
    }
}

// ---- The text as characters ----

struct Text {
    cs: Vec<char>,
    /// Byte offset of each character, and the length at the end.
    offs: Vec<usize>,
}

impl Text {
    fn new(s: &str) -> Self {
        let mut cs = Vec::new();
        let mut offs = Vec::new();
        for (i, c) in s.char_indices() {
            cs.push(c);
            offs.push(i);
        }
        offs.push(s.len());
        Text { cs, offs }
    }

    fn at(&self, i: usize) -> Option<char> {
        self.cs.get(i).copied()
    }

    fn before(&self, i: usize) -> Option<char> {
        i.checked_sub(1).and_then(|j| self.cs.get(j).copied())
    }

    /// Whether character `i` starts a word: nothing or a non-word character before it.
    fn boundary_before(&self, i: usize) -> bool {
        self.before(i).is_none_or(|c| !is_word(c))
    }

    fn boundary_after(&self, i: usize) -> bool {
        self.at(i).is_none_or(|c| !is_word(c))
    }

    fn starts_with_ci(&self, i: usize, s: &str) -> bool {
        s.chars()
            .enumerate()
            .all(|(k, c)| self.at(i + k).is_some_and(|x| x.eq_ignore_ascii_case(&c)))
    }

    /// The start of each line (character index) and where its text ends (before the newline).
    fn lines(&self) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut start = 0;
        for (i, c) in self.cs.iter().enumerate() {
            if *c == '\n' {
                out.push((start, i));
                start = i + 1;
            }
        }
        if start < self.cs.len() {
            out.push((start, self.cs.len()));
        }
        out
    }

    fn slice(&self, a: usize, b: usize) -> String {
        self.cs[a..b].iter().collect()
    }

    fn bytes(&self, a: usize, b: usize) -> (usize, usize) {
        (self.offs[a], self.offs[b])
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

type Found = Vec<(usize, usize)>;

// ---- The rules ----

/// A bracket character of the placeholder form itself, in the original.
fn rule_brackets(t: &Text) -> Found {
    (0..t.cs.len())
        .filter(|&i| t.cs[i] == OPEN || t.cs[i] == CLOSE)
        .map(|i| (i, i + 1))
        .collect()
}

fn fence_start(line: &str) -> Option<(char, usize)> {
    let trimmed = line.trim_start();
    let marker = trimmed.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let n = trimmed.chars().take_while(|c| *c == marker).count();
    if n < 3 {
        return None;
    }
    let rest: String = trimmed.chars().skip(n).collect();
    // An opening backtick fence has no backtick in its info string.
    if marker == '`' && rest.contains('`') {
        return None;
    }
    Some((marker, n))
}

fn fence_closes(line: &str, marker: char, n: usize) -> bool {
    let trimmed = line.trim();
    let run = trimmed.chars().take_while(|c| *c == marker).count();
    run >= n && trimmed.chars().skip(run).all(char::is_whitespace)
}

/// Fenced code blocks, whole, from the start of the opening line to the end of the closing one.
fn rule_fences(t: &Text) -> Found {
    let lines = t.lines();
    let mut out = Vec::new();
    let mut open: Option<(usize, char, usize)> = None;
    for &(a, b) in &lines {
        let line = t.slice(a, b);
        match open {
            None => {
                if let Some((m, n)) = fence_start(&line) {
                    open = Some((a, m, n));
                }
            }
            Some((start, m, n)) => {
                if fence_closes(&line, m, n) {
                    out.push((start, trim_cr(t, start, b)));
                    open = None;
                }
            }
        }
    }
    if let Some((start, _, _)) = open {
        out.push((start, trim_cr(t, start, t.cs.len())));
    }
    out
}

fn trim_cr(t: &Text, start: usize, mut end: usize) -> usize {
    while end > start && matches!(t.cs[end - 1], '\r' | '\n') {
        end -= 1;
    }
    end
}

fn is_table_separator(line: &str) -> bool {
    let l = line.trim();
    l.contains('-')
        && l.contains('|')
        && l.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t'))
}

/// Tables: a line with a bar, a separator line, and the lines after it that have a bar.
fn rule_tables(t: &Text) -> Found {
    let lines = t.lines();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < lines.len() {
        let head = t.slice(lines[i].0, lines[i].1);
        let sep = t.slice(lines[i + 1].0, lines[i + 1].1);
        if head.contains('|') && is_table_separator(&sep) {
            let mut last = i + 1;
            while last + 1 < lines.len() {
                let l = t.slice(lines[last + 1].0, lines[last + 1].1);
                if l.trim().is_empty() || !l.contains('|') {
                    break;
                }
                last += 1;
            }
            out.push((lines[i].0, trim_cr(t, lines[i].0, lines[last].1)));
            i = last + 1;
        } else {
            i += 1;
        }
    }
    out
}

/// Inline code: a run of backticks to the next run of the same length, within one paragraph.
fn rule_inline_code(t: &Text) -> Found {
    let mut out = Vec::new();
    let n = t.cs.len();
    let mut i = 0;
    while i < n {
        if t.cs[i] != '`' {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < n && t.cs[j] == '`' {
            j += 1;
        }
        let run = j - i;
        let mut k = j;
        let mut found = None;
        while k < n {
            if t.cs[k] == '\n' && t.at(k + 1) == Some('\n') {
                break;
            }
            if t.cs[k] == '`' {
                let mut e = k;
                while e < n && t.cs[e] == '`' {
                    e += 1;
                }
                if e - k == run {
                    found = Some(e);
                    break;
                }
                k = e;
            } else {
                k += 1;
            }
        }
        match found {
            Some(e) => {
                out.push((i, e));
                i = e;
            }
            None => i = j,
        }
    }
    out
}

/// `<https://…>`, `<mailto:…>` and `<name@host.tld>`.
fn rule_autolinks(t: &Text) -> Found {
    let mut out = Vec::new();
    let n = t.cs.len();
    let mut i = 0;
    while i < n {
        if t.cs[i] == '<' {
            let mut j = i + 1;
            while j < n && !matches!(t.cs[j], '>' | '<' | '\n') && !t.cs[j].is_whitespace() {
                j += 1;
            }
            if j < n && t.cs[j] == '>' && j > i + 1 {
                let body = t.slice(i + 1, j);
                let scheme = body.split_once(':').is_some_and(|(s, rest)| {
                    !rest.is_empty()
                        && s.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                        && s.chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
                });
                let mail = body.contains('@') && body.contains('.') && !body.contains(':');
                if scheme || mail {
                    out.push((i, j + 1));
                    i = j + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

/// HTML tags: `<div class="x">`, `</b>`, `<br/>`, `<!-- -->` openers.
fn rule_html_tags(t: &Text) -> Found {
    let mut out = Vec::new();
    let n = t.cs.len();
    let mut i = 0;
    while i < n {
        if t.cs[i] == '<'
            && t.at(i + 1)
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '/' || c == '!')
        {
            let mut j = i + 1;
            while j < n && !matches!(t.cs[j], '>' | '<' | '\n') {
                j += 1;
            }
            if j < n && t.cs[j] == '>' {
                out.push((i, j + 1));
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// The address inside `[text](address)`; the text stays for the translator.
fn rule_link_urls(t: &Text) -> Found {
    let mut out = Vec::new();
    let n = t.cs.len();
    let mut i = 0;
    while i + 1 < n {
        if t.cs[i] == ']' && t.cs[i + 1] == '(' {
            let start = i + 2;
            let mut depth = 1;
            let mut j = start;
            while j < n && t.cs[j] != '\n' {
                match t.cs[j] {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            if j < n && t.cs[j] == ')' && j > start {
                let inner = t.slice(start, j);
                // The address ends at the first space; a title after it is text.
                let end = inner
                    .find(char::is_whitespace)
                    .map(|b| start + inner[..b].chars().count())
                    .unwrap_or(j);
                let rest = t.slice(end, j);
                let rest = rest.trim();
                let plain = rest.is_empty() || rest.starts_with('"') || rest.starts_with('\'');
                if plain && end > start {
                    out.push((start, end));
                    i = j + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

fn trim_url_end(t: &Text, start: usize, mut end: usize) -> usize {
    while end > start {
        let c = t.cs[end - 1];
        if matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"') {
            end -= 1;
        } else if matches!(c, ')' | ']' | '}') {
            let open = match c {
                ')' => '(',
                ']' => '[',
                _ => '{',
            };
            let opens = t.cs[start..end].iter().filter(|x| **x == open).count();
            let closes = t.cs[start..end].iter().filter(|x| **x == c).count();
            if closes > opens {
                end -= 1;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    end
}

fn run_to_space(t: &Text, start: usize) -> usize {
    let mut j = start;
    while j < t.cs.len() && !t.cs[j].is_whitespace() && !matches!(t.cs[j], '<' | '>' | '"') {
        j += 1;
    }
    j
}

fn rule_bare_urls(t: &Text) -> Found {
    let mut out = Vec::new();
    let mut i = 0;
    while i < t.cs.len() {
        if t.boundary_before(i)
            && (t.starts_with_ci(i, "http://") || t.starts_with_ci(i, "https://"))
        {
            let end = trim_url_end(t, i, run_to_space(t, i));
            if end > i + 7 {
                out.push((i, end));
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn rule_emails(t: &Text) -> Found {
    let mut out = Vec::new();
    let n = t.cs.len();
    let mail = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+');
    let mut i = 0;
    while i < n {
        if t.cs[i] == '@' && i > 0 && mail(t.cs[i - 1]) {
            let mut a = i;
            while a > 0 && mail(t.cs[a - 1]) {
                a -= 1;
            }
            let mut b = i + 1;
            while b < n && mail(t.cs[b]) {
                b += 1;
            }
            while b > i + 1 && matches!(t.cs[b - 1], '.' | '-') {
                b -= 1;
            }
            let domain = t.slice(i + 1, b);
            if a < i && domain.contains('.') && !domain.starts_with('.') {
                out.push((a, b));
                i = b;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn rule_windows_paths(t: &Text) -> Found {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 2 < t.cs.len() {
        if t.cs[i].is_ascii_alphabetic()
            && t.cs[i + 1] == ':'
            && matches!(t.cs[i + 2], '\\' | '/')
            && t.boundary_before(i)
        {
            let mut end = run_to_space(t, i);
            // A folder with a space in its name (`C:\Program Files\Helm`): a backslash path goes
            // on through a space while the next word still has a backslash in it.
            if t.cs[i + 2] == '\\' {
                while t.at(end) == Some(' ') {
                    let next = run_to_space(t, end + 1);
                    if next > end + 1 && t.cs[end + 1..next].contains(&'\\') {
                        end = next;
                    } else {
                        break;
                    }
                }
            }
            let end = trim_url_end(t, i, end);
            if end > i + 3 {
                out.push((i, end));
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// A relative Windows path (`host\crates\spanish\src\lib.rs`): two or more names of letters,
/// digits, `.`, `_` and `-` joined by single backslashes, without the full stop after it.
fn rule_backslash_paths(t: &Text) -> Found {
    let name = |c: char| c.is_alphanumeric() || matches!(c, '.' | '_' | '-');
    let mut out = Vec::new();
    let n = t.cs.len();
    let mut i = 0;
    while i < n {
        if !name(t.cs[i]) || !t.boundary_before(i) || t.before(i) == Some('\\') {
            i += 1;
            continue;
        }
        let mut j = i;
        let mut parts = 1;
        while j < n {
            if name(t.cs[j]) {
                j += 1;
            } else if t.cs[j] == '\\' && t.at(j + 1).is_some_and(name) {
                parts += 1;
                j += 1;
            } else {
                break;
            }
        }
        let mut end = j;
        while end > i && t.cs[end - 1] == '.' {
            end -= 1;
        }
        if parts >= 2 && t.at(j) != Some('\\') {
            out.push((i, end));
        }
        i = j.max(i + 1);
    }
    out
}

fn rule_uuids(t: &Text) -> Found {
    const SHAPE: [usize; 5] = [8, 4, 4, 4, 12];
    let mut out = Vec::new();
    let mut i = 0;
    while i < t.cs.len() {
        if t.cs[i].is_ascii_hexdigit() && t.boundary_before(i) {
            let mut j = i;
            let mut ok = true;
            for (k, len) in SHAPE.iter().enumerate() {
                if k > 0 {
                    if t.at(j) != Some('-') {
                        ok = false;
                        break;
                    }
                    j += 1;
                }
                for _ in 0..*len {
                    if t.at(j).is_some_and(|c| c.is_ascii_hexdigit()) {
                        j += 1;
                    } else {
                        ok = false;
                        break;
                    }
                }
                if !ok {
                    break;
                }
            }
            if ok && t.boundary_after(j) {
                out.push((i, j));
                i = j;
                continue;
            }
        }
        i += 1;
    }
    out
}

const FILE_EXTENSIONS: [&str; 44] = [
    "rs", "ts", "tsx", "js", "jsx", "mjs", "cjs", "json", "md", "toml", "yml", "yaml", "py", "cs",
    "go", "css", "scss", "html", "htm", "txt", "lock", "sh", "ps1", "cfg", "ini", "sql", "exe",
    "dll", "kt", "kts", "java", "c", "h", "cpp", "hpp", "xml", "svg", "png", "jpg", "log", "env",
    "csv", "pdf", "zip",
];

fn path_chars(c: char) -> bool {
    !c.is_whitespace()
        && !matches!(
            c,
            '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '"' | '\'' | ',' | ';' | '`' | '*'
        )
}

fn looks_like_slash_path(token: &str) -> bool {
    let segments: Vec<&str> = token.split('/').collect();
    let named: Vec<&&str> = segments.iter().filter(|s| !s.is_empty()).collect();
    if named.is_empty() || !token.chars().any(char::is_alphanumeric) {
        return false;
    }
    if token.chars().any(|c| c == ':') && !token.starts_with("~/") {
        return false;
    }
    let rooted = token.starts_with('/') || token.starts_with("./") || token.starts_with("../");
    let home = token.starts_with("~/");
    if rooted || home {
        // "/" and "//" alone, and a rooted word that is only punctuation, are not paths.
        return named.iter().any(|s| s.chars().any(char::is_alphanumeric));
    }
    if named.len() < 2 {
        return false;
    }
    if named.iter().all(|s| s.chars().all(|c| c.is_ascii_digit())) {
        return false;
    }
    let slashes = token.matches('/').count();
    let last = *named[named.len() - 1];
    let has_ext = last.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty()
            && (1..=5).contains(&ext.len())
            && ext.chars().all(|c| c.is_ascii_alphanumeric())
    });
    let first = *named[0];
    slashes >= 2
        || has_ext
        || first
            .chars()
            .any(|c| matches!(c, '.' | '_' | '-') || c.is_ascii_digit())
        // Two plain names (`host/crates`, `src/tests`) are a path unless both read as everyday
        // English, as in `and/or`, `he/she` or `yes/no`.
        || (named.len() == 2 && !named.iter().all(|s| prose_word(s)))
}

/// Words that are joined by a slash in ordinary prose: the most common English words, a few that
/// pair up often, and single letters (`s/he`, `w/o`).
fn prose_word(s: &str) -> bool {
    const PAIRED: [&str; 10] = [
        "true", "false", "read", "write", "input", "output", "either", "female", "male", "plus",
    ];
    let w = s.to_lowercase();
    w.chars().count() == 1
        || PAIRED.contains(&w.as_str())
        || crate::lexicon::common_english(&w)
}

fn rule_slash_paths(t: &Text) -> Found {
    let mut out = Vec::new();
    let n = t.cs.len();
    let mut i = 0;
    while i < n {
        if !path_chars(t.cs[i]) {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < n && path_chars(t.cs[j]) {
            j += 1;
        }
        let mut end = j;
        while end > i && matches!(t.cs[end - 1], '.' | ':' | '!' | '?') {
            end -= 1;
        }
        let token = t.slice(i, end);
        if token.contains('/') && looks_like_slash_path(&token) {
            out.push((i, end));
        }
        i = j;
    }
    out
}

fn rule_file_names(t: &Text) -> Found {
    let name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.');
    let mut out = Vec::new();
    let n = t.cs.len();
    let mut i = 0;
    while i < n {
        if !name(t.cs[i]) {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < n && name(t.cs[j]) {
            j += 1;
        }
        let mut end = j;
        while end > i && t.cs[end - 1] == '.' {
            end -= 1;
        }
        let word = t.slice(i, end);
        let lower = word.to_ascii_lowercase();
        let known_ext = lower.rsplit_once('.').is_some_and(|(stem, ext)| {
            stem.chars().any(|c| c.is_ascii_alphanumeric()) && FILE_EXTENSIONS.contains(&ext)
        });
        let dotfile = lower.starts_with('.')
            && lower.len() >= 3
            && !lower[1..].contains('.')
            && lower[1..].chars().all(|c| c.is_ascii_lowercase())
            && t.boundary_before(i);
        let bare = matches!(word.as_str(), "Dockerfile" | "Makefile");
        if known_ext || dotfile || bare {
            out.push((i, end));
        }
        i = j;
    }
    out
}

/// Seven or more hexadecimal digits with at least one digit among them, and `0x…` literals.
fn rule_hex(t: &Text) -> Found {
    let mut out = Vec::new();
    let n = t.cs.len();
    let mut i = 0;
    while i < n {
        if t.cs[i].is_ascii_alphanumeric() && t.boundary_before(i) {
            let mut j = i;
            while j < n && t.cs[j].is_ascii_alphanumeric() {
                j += 1;
            }
            let word = t.slice(i, j);
            let lower = word.to_ascii_lowercase();
            let is_hex = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_hexdigit());
            let literal = lower.strip_prefix("0x").is_some_and(is_hex);
            let sha = word.len() >= 7
                && is_hex(&word)
                && word.chars().any(|c| c.is_ascii_digit())
                && word.chars().any(|c| c.is_ascii_alphabetic());
            if (literal || sha) && t.boundary_after(j) {
                out.push((i, j));
            }
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

/// `#123`.
fn rule_issue_numbers(t: &Text) -> Found {
    let mut out = Vec::new();
    let n = t.cs.len();
    let mut i = 0;
    while i < n {
        if t.cs[i] == '#' && t.boundary_before(i) && t.at(i + 1).is_some_and(|c| c.is_ascii_digit())
        {
            let mut j = i + 1;
            while j < n && t.cs[j].is_ascii_digit() {
                j += 1;
            }
            if t.boundary_after(j) {
                out.push((i, j));
                i = j;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// `@name` and `@scope/name`.
fn rule_mentions(t: &Text) -> Found {
    let mut out = Vec::new();
    let n = t.cs.len();
    let mut i = 0;
    while i < n {
        if t.cs[i] == '@'
            && t.boundary_before(i)
            && t.at(i + 1)
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            let mut j = i + 1;
            while j < n
                && (t.cs[j].is_ascii_alphanumeric() || matches!(t.cs[j], '_' | '-' | '.' | '/'))
            {
                j += 1;
            }
            while j > i + 1 && matches!(t.cs[j - 1], '.' | '-' | '/') {
                j -= 1;
            }
            out.push((i, j));
            i = j;
            continue;
        }
        i += 1;
    }
    out
}

fn digits_from(t: &Text, mut i: usize) -> usize {
    while t.at(i).is_some_and(|c| c.is_ascii_digit()) {
        i += 1;
    }
    i
}

/// `1.2.3`, `v2.0`, `1.4.0-beta2`.
fn rule_versions(t: &Text) -> Found {
    let mut out = Vec::new();
    let n = t.cs.len();
    let mut i = 0;
    while i < n {
        let v = t.cs[i] == 'v' || t.cs[i] == 'V';
        let d = if v { i + 1 } else { i };
        if (t.cs[i].is_ascii_digit() || (v && t.at(d).is_some_and(|c| c.is_ascii_digit())))
            && t.boundary_before(i)
            && t.before(i) != Some('.')
        {
            let mut j = digits_from(t, d);
            let mut parts = 0;
            while t.at(j) == Some('.') && t.at(j + 1).is_some_and(|c| c.is_ascii_digit()) {
                j = digits_from(t, j + 1);
                parts += 1;
            }
            if parts >= 1 {
                // A pre-release tail: `-beta2`, `-rc.1`.
                if t.at(j) == Some('-') && t.at(j + 1).is_some_and(|c| c.is_ascii_alphabetic()) {
                    let mut k = j + 1;
                    while t
                        .at(k)
                        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '.')
                    {
                        k += 1;
                    }
                    while k > j + 1 && t.cs[k - 1] == '.' {
                        k -= 1;
                    }
                    j = k;
                }
                if t.boundary_after(j) {
                    out.push((i, j));
                    i = j;
                    continue;
                }
            }
            i = j.max(i + 1);
            continue;
        }
        i += 1;
    }
    out
}

const UNITS: [&str; 24] = [
    "B", "KB", "MB", "GB", "TB", "kB", "KiB", "MiB", "GiB", "ms", "s", "sec", "px", "Hz", "kHz",
    "MHz", "GHz", "fps", "rpm", "cm", "mm", "km", "kg", "mg",
];

/// Whether only blanks lie between the start of the line and `i`. At the start of a piece that
/// does not begin the whole text, the line began before it, so nothing can be said.
fn line_start_before(t: &Text, i: usize, text_start: bool) -> bool {
    let mut k = i;
    while k > 0 {
        match t.cs[k - 1] {
            '\n' => return true,
            c if c == ' ' || c == '\t' => k -= 1,
            _ => return false,
        }
    }
    text_start
}

/// Numbers with their unit or percent sign, times (`10:30`) and money (`$5`). A list marker such
/// as `1.` at the start of a line is left alone.
fn rule_numbers(t: &Text, text_start: bool) -> Found {
    let mut out = Vec::new();
    let n = t.cs.len();
    let mut i = 0;
    while i < n {
        if !t.cs[i].is_ascii_digit() || !t.boundary_before(i) {
            i += 1;
            continue;
        }
        let mut j = digits_from(t, i);
        // 1,200 and 3.5 and 10:30.
        while matches!(t.at(j), Some('.' | ',' | ':'))
            && t.at(j + 1).is_some_and(|c| c.is_ascii_digit())
        {
            j = digits_from(t, j + 1);
        }
        // A list marker.
        let marker = matches!(t.at(j), Some('.' | ')'))
            && t.at(j + 1)
                .is_none_or(|c| c == ' ' || c == '\t' || c == '\n')
            && line_start_before(t, i, text_start);
        if marker {
            i = j;
            continue;
        }
        let mut end = j;
        // A unit stuck to the number: 30ms, 5GB, 80%, 2nd.
        let mut k = j;
        while t.at(k).is_some_and(|c| c.is_ascii_alphabetic()) {
            k += 1;
        }
        if k > j {
            if k - j <= 4 && t.boundary_after(k) {
                end = k;
            } else {
                // Part of a longer word (3dmodel): not a number on its own.
                i = k.max(i + 1);
                continue;
            }
        } else if t.at(j) == Some('%') {
            end = j + 1;
        } else if t.at(j) == Some(' ') {
            // A unit after a space: 5 GB, 30 ms.
            let mut u = j + 1;
            while t.at(u).is_some_and(|c| c.is_ascii_alphabetic() || c == '%') {
                u += 1;
            }
            let unit = t.slice(j + 1, u);
            if u > j + 1 && UNITS.contains(&unit.as_str()) && t.boundary_after(u) {
                end = u;
            }
        }
        let start = if i > 0 && matches!(t.cs[i - 1], '$' | '£' | '€') {
            i - 1
        } else {
            i
        };
        out.push((start, end));
        i = end.max(i + 1);
    }
    out
}

// ---- Putting the rules together ----

enum Piece {
    Plain(String),
    Ph(usize),
}

struct Work {
    pieces: Vec<Piece>,
    spans: Vec<Span>,
}

impl Work {
    fn apply(&mut self, kind: SpanKind, find: &dyn Fn(&Text, bool) -> Found) {
        let old = std::mem::take(&mut self.pieces);
        for (idx, piece) in old.into_iter().enumerate() {
            let Piece::Plain(s) = piece else {
                self.pieces.push(piece);
                continue;
            };
            let t = Text::new(&s);
            let found = find(&t, idx == 0);
            let mut at = 0;
            for (a, b) in found {
                let (ba, bb) = t.bytes(a, b);
                if ba < at || bb <= ba {
                    continue;
                }
                if ba > at {
                    self.pieces.push(Piece::Plain(s[at..ba].to_owned()));
                }
                self.spans.push(Span {
                    text: s[ba..bb].to_owned(),
                    kind,
                });
                self.pieces.push(Piece::Ph(self.spans.len()));
                at = bb;
            }
            if at < s.len() {
                self.pieces.push(Piece::Plain(s[at..].to_owned()));
            }
        }
    }
}

/// Take every piece of `src` that must stay as written out of it.
pub fn protect(src: &str) -> Protected {
    let mut w = Work {
        pieces: vec![Piece::Plain(src.to_owned())],
        spans: Vec::new(),
    };
    w.apply(SpanKind::Inline, &|t, _| rule_brackets(t));
    w.apply(SpanKind::Fence, &|t, _| rule_fences(t));
    w.apply(SpanKind::Table, &|t, _| rule_tables(t));
    w.apply(SpanKind::Inline, &|t, _| rule_inline_code(t));
    w.apply(SpanKind::Inline, &|t, _| rule_autolinks(t));
    w.apply(SpanKind::Inline, &|t, _| rule_html_tags(t));
    w.apply(SpanKind::Inline, &|t, _| rule_link_urls(t));
    w.apply(SpanKind::Inline, &|t, _| rule_bare_urls(t));
    w.apply(SpanKind::Inline, &|t, _| rule_emails(t));
    w.apply(SpanKind::Inline, &|t, _| rule_windows_paths(t));
    w.apply(SpanKind::Inline, &|t, _| rule_backslash_paths(t));
    w.apply(SpanKind::Inline, &|t, _| rule_uuids(t));
    w.apply(SpanKind::Inline, &|t, _| rule_slash_paths(t));
    w.apply(SpanKind::Inline, &|t, _| rule_file_names(t));
    w.apply(SpanKind::Inline, &|t, _| rule_hex(t));
    w.apply(SpanKind::Inline, &|t, _| rule_issue_numbers(t));
    w.apply(SpanKind::Inline, &|t, _| rule_mentions(t));
    w.apply(SpanKind::Inline, &|t, _| rule_versions(t));
    w.apply(SpanKind::Inline, &|t, first| rule_numbers(t, first));
    // Number the placeholders in the order they appear.
    let mut text = String::with_capacity(src.len());
    let mut spans = Vec::with_capacity(w.spans.len());
    for p in &w.pieces {
        match p {
            Piece::Plain(s) => text.push_str(s),
            Piece::Ph(n) => {
                spans.push(w.spans[n - 1].clone());
                text.push(OPEN);
                text.push_str(&spans.len().to_string());
                text.push(CLOSE);
            }
        }
    }
    Protected { text, spans }
}

/// The numbers of the placeholders in a text, in order. `None` for a bracket with no whole
/// placeholder around it.
pub fn placeholders(text: &str) -> Option<Vec<usize>> {
    let cs: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < cs.len() {
        match cs[i] {
            OPEN => {
                let (n, next) = read_placeholder(&cs, i)?;
                out.push(n);
                i = next;
            }
            CLOSE => return None,
            _ => i += 1,
        }
    }
    Some(out)
}

/// `⟦`, optional spaces, digits, optional spaces, `⟧`.
fn read_placeholder(cs: &[char], open: usize) -> Option<(usize, usize)> {
    let mut i = open + 1;
    while cs.get(i).is_some_and(|c| *c == ' ') {
        i += 1;
    }
    let from = i;
    while cs.get(i).is_some_and(|c| c.is_ascii_digit()) {
        i += 1;
    }
    if i == from || i - from > 6 {
        return None;
    }
    let n: usize = cs[from..i].iter().collect::<String>().parse().ok()?;
    while cs.get(i).is_some_and(|c| *c == ' ') {
        i += 1;
    }
    (cs.get(i) == Some(&CLOSE)).then_some((n, i + 1))
}

/// Put the pieces back. Every placeholder of `spans` must appear exactly once, none may be made
/// up, and no bracket may be left over; with `allow_missing`, a placeholder may be left out (a
/// summary has no room for them all) but is never repeated or made up.
pub fn restore(
    rendered: &str,
    spans: &[Span],
    allow_missing: bool,
) -> Result<String, RestoreError> {
    let cs: Vec<char> = rendered.chars().collect();
    let mut seen = vec![false; spans.len()];
    let mut out = String::with_capacity(rendered.len());
    let mut i = 0;
    while i < cs.len() {
        match cs[i] {
            OPEN => {
                let (n, next) = read_placeholder(&cs, i).ok_or(RestoreError::Mangled)?;
                if n == 0 || n > spans.len() {
                    return Err(RestoreError::Invented(n));
                }
                if std::mem::replace(&mut seen[n - 1], true) {
                    return Err(RestoreError::Duplicated(n));
                }
                let span = &spans[n - 1];
                if span.block() {
                    if !out.is_empty() && !out.ends_with('\n') {
                        out.push_str("\n\n");
                    }
                    out.push_str(&span.text);
                    if cs.get(next).is_some_and(|c| *c != '\n') {
                        out.push_str("\n\n");
                    }
                } else {
                    out.push_str(&span.text);
                }
                i = next;
            }
            CLOSE => return Err(RestoreError::Mangled),
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    if !allow_missing {
        if let Some(k) = seen.iter().position(|s| !s) {
            return Err(RestoreError::Lost(k + 1));
        }
    }
    Ok(out)
}
