//! A password manager's share link, caught in text before anything else reads it. Whoever holds
//! such a link holds the password, so it is taken out of every message on its way in, and only the
//! [`LinkKeeper`] ever sees it.
//!
//! The window matches the same links by the same table of examples
//! (`ui/src/composer/loginLink.examples.json`).

/// What stands where a link was.
pub const PLACEHOLDER: &str = "[login link kept by Helm]";

/// What rides a message that holds [`PLACEHOLDER`], for the chat alone.
pub const CHAT_LINE: &str = "The user shared a saved login as a link. Helm kept the link and is importing it; you will be told when it is saved. Do not ask for the link or the password.";

const SCHEME: &str = "https://";
const ADDRESS: &[u8] = b"share.dashlane.com/";
const ID_LEN: usize = 36;
const KEY_LEN: usize = 128;

/// Whoever keeps a caught link.
pub trait LinkKeeper: Send + Sync {
    /// Seal `link` for `chat_id` (empty when no chat is known yet), answering the id it is kept
    /// under. The same link kept twice is one.
    fn keep(&self, chat_id: &str, link: &str) -> Option<String>;
    /// Name the chat of a link kept before its chat was known.
    fn assign(&self, id: &str, chat_id: &str);
}

/// A position in the text that steps over a line break, as a wrapped link has one.
#[derive(Clone, Copy)]
struct Cursor<'a> {
    text: &'a [u8],
    at: usize,
}

impl Cursor<'_> {
    fn next(&mut self) -> Option<u8> {
        let mut at = self.at;
        let mut broke = false;
        while let Some(b @ (b' ' | b'\t' | b'\r' | b'\n')) = self.text.get(at) {
            broke |= matches!(b, b'\r' | b'\n');
            at += 1;
        }
        // Spaces without a line break end a link.
        if !broke {
            at = self.at;
        }
        let b = *self.text.get(at)?;
        self.at = at + 1;
        Some(b)
    }
}

/// The link that starts at `start`, as `(end, link)`.
fn at(text: &[u8], start: usize) -> Option<(usize, String)> {
    let first = *text.get(start)?;
    let mut c = Cursor {
        text,
        at: start + 1,
    };
    let rest = if first.eq_ignore_ascii_case(&b'h') {
        for want in &SCHEME.as_bytes()[1..] {
            if !c.next()?.eq_ignore_ascii_case(want) {
                return None;
            }
        }
        ADDRESS
    } else {
        // Without its scheme: the host must not be the tail of another name or address.
        let before = start.checked_sub(1).and_then(|i| text.get(i));
        let joined = before.is_some_and(|b| b.is_ascii_alphanumeric() || b".-/".contains(b));
        if joined || !first.eq_ignore_ascii_case(&ADDRESS[0]) {
            return None;
        }
        &ADDRESS[1..]
    };
    for want in rest {
        if !c.next()?.eq_ignore_ascii_case(want) {
            return None;
        }
    }
    let mut link = format!("{SCHEME}{}", String::from_utf8_lossy(ADDRESS));
    for _ in 0..ID_LEN {
        let b = c.next()?;
        if !(b.is_ascii_hexdigit() || b == b'-') {
            return None;
        }
        link.push(char::from(b));
    }
    match c.next()? {
        b'#' => {}
        b'%' if c.next()? == b'2' && c.next()? == b'3' => {}
        _ => return None,
    }
    link.push('#');
    for _ in 0..KEY_LEN {
        let b = c.next()?;
        if !b.is_ascii_hexdigit() {
            return None;
        }
        link.push(char::from(b));
    }
    Some((c.at, link))
}

/// Every link in `text`, as `(start, end, link)`; the link is written plainly, without the line
/// breaks or the encoding it arrived with.
fn find(text: &str) -> Vec<(usize, usize, String)> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match at(bytes, i) {
            // A link starts and ends on ASCII, so both are character boundaries.
            Some((end, link)) => {
                found.push((i, end, link));
                i = end;
            }
            None => i += 1,
        }
    }
    found
}

/// Whether `text` holds a link.
pub fn contains(text: &str) -> bool {
    redact(text).is_some()
}

/// `text` with each link replaced by [`PLACEHOLDER`], and the links; `None` when it holds none.
pub fn redact(text: &str) -> Option<(String, Vec<String>)> {
    let found = find(text);
    #[cfg(feature = "test-uncaught")]
    let found: Vec<_> = found
        .into_iter()
        .filter(|(_, _, link)| !uncaught::is(link))
        .collect();
    if found.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    let mut links = Vec::with_capacity(found.len());
    let mut done = 0;
    for (start, end, link) in found {
        out.push_str(&text[done..start]);
        out.push_str(PLACEHOLDER);
        done = end;
        links.push(link);
    }
    out.push_str(&text[done..]);
    Some((out, links))
}

/// Tests only: links that pass through uncaught, so a test can show that its search finds one.
#[cfg(feature = "test-uncaught")]
pub mod uncaught {
    use std::sync::Mutex;

    static THROUGH: Mutex<Vec<String>> = Mutex::new(Vec::new());

    pub fn let_through(link: &str) {
        THROUGH.lock().unwrap().push(link.to_owned());
    }

    pub(super) fn is(link: &str) -> bool {
        THROUGH.lock().unwrap().iter().any(|l| l == link)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shared_examples() {
        let table: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../ui/src/composer/loginLink.examples.json"
        ))
        .unwrap();
        assert_eq!(table["placeholder"], PLACEHOLDER);
        for row in table["matches"].as_array().unwrap() {
            let name = &row["name"];
            let (text, links) = redact(row["text"].as_str().unwrap()).expect("caught");
            assert_eq!(text, row["redacted"].as_str().unwrap(), "{name}");
            assert_eq!(serde_json::json!(links), row["links"], "{name}");
        }
        for row in table["misses"].as_array().unwrap() {
            assert_eq!(
                redact(row["text"].as_str().unwrap()),
                None,
                "{}",
                row["name"]
            );
        }
    }
}
