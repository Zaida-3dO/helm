//! The group's log note: the pure editor, and the tool that calls it.
//!
//! A group whose owner set up a log note keeps its entries in a markdown note: month sections
//! (`### <Month> <YYYY>`, newest first, under the note's opening code block) and, under each,
//! numbered lines `N. [[YYYY-MM-DD, Ddd]]: Name score; Name score; short title`. The day name is
//! always computed from the date, and the people and the allowed scores come from the group's
//! settings, never from a message. The editing is pure: it turns a note's text and one entry into
//! the note's new text — it places the entry under the right month, keeps the month's lines in
//! date order, renumbers them, checks the entry, and corrects the newest entry's date, title or
//! scores. The tool at the bottom of this file reads and writes the file around that editor and
//! answers `app_telegram_group_note`.

use chrono::{Datelike, NaiveDate};
use helm_hosttools::{HostToolRegistry, ToolCtx, ToolError, ToolResult, ToolSpec};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::Write;
use std::path::Path;

/// Where a group's log note lives: the file, the names its lines hold, and the scores they may
/// take. The owner sets it in the group's settings; it is checked when the settings are saved.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteLog {
    /// The note's full path.
    pub path: String,
    /// The names in line order, 1 to 4 of them.
    pub people: Vec<String>,
    /// The scores an entry may hold; the settings default is 0, 0.5 and 1.
    #[serde(default = "default_scores")]
    pub scores: Vec<f64>,
}

fn default_scores() -> Vec<f64> {
    vec![0.0, 0.5, 1.0]
}

impl NoteLog {
    /// Whether the note's own settings check out: an absolute path ending in `.md`, 1 to 4
    /// people's names of letters, spaces, `-` or `'`, and 1 to 5 allowed scores between 0 and 10.
    /// The fault, for the settings refusal that names the group around it.
    pub fn check(&self) -> Result<(), String> {
        let path = Path::new(&self.path);
        if self.path.chars().any(char::is_control) {
            return Err("path cannot hold a line break or a control character".into());
        }
        if !path.is_absolute()
            || path
                .extension()
                .is_none_or(|e| !e.eq_ignore_ascii_case("md"))
        {
            return Err("path must be an absolute path ending in .md".into());
        }
        if !(1..=4).contains(&self.people.len()) {
            return Err("people must name 1 to 4 people".into());
        }
        let mut seen: Vec<&str> = Vec::with_capacity(self.people.len());
        for p in &self.people {
            if p.chars().count() > 20 || p.trim().is_empty() || p.trim() != p {
                return Err(
                    "each name must be 1 to 20 characters, with no space at its ends".into(),
                );
            }
            if !p
                .chars()
                .all(|c| c.is_alphabetic() || c == ' ' || c == '-' || c == '\'')
            {
                return Err("names may only hold letters, spaces, - or '".into());
            }
            if seen.contains(&p.as_str()) {
                return Err(format!("{} is listed twice.", p));
            }
            seen.push(p);
        }
        if !(1..=5).contains(&self.scores.len())
            || !self.scores.iter().all(|s| (0.0..=10.0).contains(s))
        {
            return Err("scores must be 1 to 5 allowed values, each between 0 and 10".into());
        }
        Ok(())
    }
}

/// One numbered line of the note.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub date: NaiveDate,
    /// Each person's score, in the order the line prints them.
    pub scores: Vec<(String, f64)>,
    pub title: Option<String>,
}

/// What a correction changes on the newest entry. Anything left out keeps what it was; an empty
/// title clears it.
#[derive(Clone, Debug, Default)]
pub struct Correction {
    /// The date the newest entry is expected to have; a mismatch refuses the correction.
    pub from: Option<NaiveDate>,
    pub date: Option<NaiveDate>,
    pub title: Option<String>,
    pub scores: Option<Vec<(String, f64)>>,
}

/// What an edit wrote: the note's whole new text, the entry's line as it now stands, the month it
/// went under, and whether the entry was already there word for word (nothing changed then).
#[derive(Clone, Debug, PartialEq)]
pub struct Edit {
    pub text: String,
    pub line: String,
    /// The month's name and year, for example "December 2026".
    pub month: String,
    /// True when the entry was already in the note, word for word, and nothing changed.
    pub already: bool,
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

fn month_title(m: u32, y: i32) -> String {
    format!("{} {y}", MONTHS[(m - 1) as usize])
}

/// The day name an entry's date prints with: English, three letters, computed from the date.
fn day_name(date: NaiveDate) -> String {
    date.format("%a").to_string()
}

/// One score the way the note prints it: whole numbers without a trailing ".0" (which is how
/// Rust already prints a finite f64, so 1 prints as "1" and 0.5 as "0.5").
fn fmt_score(v: f64) -> String {
    format!("{v}")
}

/// An entry's line: "3. [[2026-12-18, Fri]]: Ana 1; Ben 0.5; Short title".
pub fn format_line(n: usize, e: &Entry) -> String {
    let mut line = format!(
        "{n}. [[{}, {}]]: ",
        e.date.format("%Y-%m-%d"),
        day_name(e.date)
    );
    let pairs: Vec<String> = e
        .scores
        .iter()
        .map(|(name, v)| format!("{name} {}", fmt_score(*v)))
        .collect();
    line.push_str(&pairs.join("; "));
    if let Some(title) = &e.title {
        line.push_str("; ");
        line.push_str(title);
    }
    line
}

/// A numbered line as it stands in the note, or `None` when it is not one of the note's own:
/// "N. [[YYYY-MM-DD, Ddd]]: P1 v1; P2 v2" with a "; title" when it has one. The day name is not
/// checked (the date rules), the spacing is loose, and the scores come back in the configured
/// people's order whatever order the line has them in.
pub fn parse_line(line: &str, people: &[String]) -> Option<(usize, Entry)> {
    let (num, rest) = line.split_once('.')?;
    if num.trim().is_empty() || !num.trim().bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let rest = rest.trim_start().strip_prefix("[[")?;
    let close = rest.find("]]")?;
    let date =
        NaiveDate::parse_from_str(rest[..close].split(',').next()?.trim(), "%Y-%m-%d").ok()?;
    let rest = rest[close + 2..].trim_start().strip_prefix(':')?;
    let mut parts = rest.split(';');
    let mut found: Vec<(usize, f64)> = Vec::with_capacity(people.len());
    for _ in 0..people.len() {
        let pair = parts.next()?.trim();
        let mut words = pair.split_whitespace();
        let score = words.next_back()?.parse::<f64>().ok()?;
        let name = words.collect::<Vec<_>>().join(" ");
        let who = people.iter().position(|p| p == &name)?;
        found.push((who, score));
    }
    let title_parts = parts.collect::<Vec<_>>().join("; ");
    let title = title_parts.trim();
    let mut scores = vec![(String::new(), 0.0); people.len()];
    for (who, score) in found {
        scores[who] = (people[who].clone(), score);
    }
    Some((
        num.trim().parse().ok()?,
        Entry {
            date,
            scores,
            title: if title.is_empty() {
                None
            } else {
                Some(title.to_string())
            },
        },
    ))
}

/// Whether an entry checks out: a real date within the last 60 days and at most tomorrow, exactly
/// the configured people each with an allowed score, and a title of at most 80 characters on one
/// line without `:`, `;`, `[` or `]` (the note's own view splits a line on those).
pub fn check_entry(log: &NoteLog, e: &Entry, today: NaiveDate) -> Result<(), String> {
    check_fields(log, e)?;
    let tomorrow = today
        .checked_add_days(chrono::Days::new(1))
        .ok_or("The date cannot be read.")?;
    let oldest = today
        .checked_sub_days(chrono::Days::new(60))
        .ok_or("The date cannot be read.")?;
    if e.date > tomorrow {
        return Err(format!(
            "The date {} is after tomorrow; entries are only for the last 60 days and today.",
            e.date.format("%Y-%m-%d")
        ));
    }
    if e.date < oldest {
        return Err(format!(
            "The date {} is more than 60 days back; entries are only for the last 60 days and today.",
            e.date.format("%Y-%m-%d")
        ));
    }
    Ok(())
}

/// The parts of [`check_entry`] that do not need today's date: the people, the scores and the
/// title. A caller that appends an entry checks the whole entry itself first.
fn check_fields(log: &NoteLog, e: &Entry) -> Result<(), String> {
    let mut seen: Vec<&str> = Vec::with_capacity(log.people.len());
    for (name, score) in &e.scores {
        if !log.people.iter().any(|p| p == name) {
            return Err(format!(
                "{} is not one of the people this note keeps ({}).",
                name,
                log.people.join(", ")
            ));
        }
        if seen.contains(&name.as_str()) {
            return Err(format!("{} appears twice in the entry.", name));
        }
        seen.push(name);
        if !log.scores.iter().any(|s| s == score) {
            let allowed = log
                .scores
                .iter()
                .map(|s| fmt_score(*s))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!(
                "{}'s score {} is not one this note allows ({allowed}).",
                name,
                fmt_score(*score)
            ));
        }
    }
    if e.scores.len() != log.people.len() {
        return Err(format!(
            "The entry needs a score for every person ({}).",
            log.people.join(", ")
        ));
    }
    if let Some(title) = &e.title {
        if title.chars().any(char::is_control) {
            return Err("The title cannot hold a line break or a control character.".into());
        }
        if title.contains([':', ';', '[', ']']) {
            return Err("The title cannot hold : ; [ or ].".into());
        }
        if title.trim().chars().count() > 80 {
            return Err("The title is at most 80 characters.".into());
        }
    }
    Ok(())
}

/// The entry as it will be written: the title trimmed (an all-space title becomes no title) and
/// the scores in the configured people's order.
fn prepared(log: &NoteLog, e: &Entry) -> Result<Entry, String> {
    let mut e = e.clone();
    e.title = e
        .title
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    let mut scores = vec![(String::new(), 0.0); log.people.len()];
    for (name, score) in &e.scores {
        let Some(who) = log.people.iter().position(|p| p == name) else {
            return Err(format!(
                "{} is not one of the people this note keeps ({}).",
                name,
                log.people.join(", ")
            ));
        };
        scores[who] = (name.clone(), *score);
    }
    e.scores = scores;
    Ok(e)
}

// ---- the note's shape -------------------------------------------------------------------------

/// The lines without their endings, and whether the note uses CRLF.
fn split_lines(text: &str) -> (Vec<String>, bool) {
    let crlf = text.contains("\r\n");
    let lines = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l).to_string())
        .collect();
    (lines, crlf)
}

fn join_lines(lines: &[String], crlf: bool) -> String {
    let sep = if crlf { "\r\n" } else { "\n" };
    lines.join(sep)
}

fn is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

/// Where the note's month sections start: after the first fenced code block's closing fence, or
/// after the front matter when there is no fence, or at the top.
fn region_start(lines: &[String]) -> usize {
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            // An opening fence: the region starts after the block's closing fence.
            for (j, closing) in lines.iter().enumerate().skip(i + 1) {
                let c = closing.trim();
                if c.len() >= 3 && c.starts_with("```") && c.bytes().all(|b| b == b'`') {
                    return j + 1;
                }
            }
            return i + 1;
        }
    }
    // No fence: front matter only counts at the very top of the note.
    if let Some(first) = lines.iter().position(|l| !is_blank(l)) {
        if lines[first].trim() == "---" {
            for (j, closing) in lines.iter().enumerate().skip(first + 1) {
                let t = closing.trim();
                if t == "---" || t == "..." {
                    return j + 1;
                }
            }
        }
    }
    0
}

/// A month heading's year and month (1 to 12), when the line is "### <Month> <YYYY>". The pair is
/// ordered year first so that two headings can be compared by age.
fn month_heading(line: &str) -> Option<(i32, u32)> {
    let rest = line.strip_prefix("###")?.trim_start();
    let (name, year) = rest.split_once(' ')?;
    let month = MONTHS.iter().position(|m| *m == name)? + 1;
    let year = year.trim();
    if year.len() != 4 || !year.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((year.parse().ok()?, month as u32))
}

/// Every month heading's line index, year and month, in the region and in order.
fn headings(lines: &[String], start: usize) -> (Vec<usize>, Vec<(i32, u32)>) {
    let mut idx = Vec::new();
    let mut ym = Vec::new();
    for (i, line) in lines.iter().enumerate().skip(start) {
        if let Some(m) = month_heading(line) {
            idx.push(i);
            ym.push(m);
        }
    }
    (idx, ym)
}

/// A section's lines run from its heading to the next line that starts with "#".
fn section_end(lines: &[String], from: usize) -> usize {
    let mut end = lines.len();
    for (i, line) in lines.iter().enumerate().skip(from + 1) {
        if line.trim_start().starts_with('#') {
            end = i;
            break;
        }
    }
    end
}

/// The number a numbered line carries, and where its "N." prefix ends.
fn entry_prefix(line: &str) -> Option<(usize, usize)> {
    let indent = line.len() - line.trim_start().len();
    let rest = &line[indent..];
    let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let after = &rest[digits..];
    if !after.starts_with('.') {
        return None;
    }
    Some((indent, indent + digits + 1))
}

/// The newest entry: the highest date in the first month section that has entries, and the line
/// it stands on.
fn latest_entry(lines: &[String], start: usize, log: &NoteLog) -> Option<(usize, Entry)> {
    let (h_idx, _) = headings(lines, start);
    for &h in &h_idx {
        let end = section_end(lines, h);
        let mut best: Option<(usize, Entry)> = None;
        for (i, line) in lines.iter().enumerate().take(end).skip(h + 1) {
            if let Some((_, e)) = parse_line(line, &log.people) {
                let keep = match &best {
                    Some((_, best_e)) => best_e.date >= e.date,
                    None => false,
                };
                if !keep {
                    best = Some((i, e));
                }
            }
        }
        if best.is_some() {
            return best;
        }
    }
    None
}

/// The numbered lines of one section, each with its line index and its parsed entry when it is
/// one of the note's own.
fn section_entries(
    lines: &[String],
    h: usize,
    end: usize,
    log: &NoteLog,
) -> Vec<(usize, Option<Entry>)> {
    (h + 1..end)
        .map(|i| (i, parse_line(&lines[i], &log.people).map(|(_, e)| e)))
        .collect()
}

/// Where a new line goes in a section that has entries: after the last one dated on or before
/// the new entry, and before the first one dated after it. With no entries at all, after the
/// heading's blank line.
fn insert_after(lines: &[String], h: usize, end: usize, date: NaiveDate, log: &NoteLog) -> usize {
    let entries = section_entries(lines, h, end, log);
    let mut at = None;
    for (i, e) in &entries {
        if let Some(e) = e {
            if e.date <= date {
                at = Some(*i);
            }
        }
    }
    if let Some(i) = at {
        return i + 1;
    }
    match entries.first() {
        Some(&(i, _)) => i,
        None => {
            let mut i = h + 1;
            while i < end && is_blank(&lines[i]) {
                i += 1;
            }
            i
        }
    }
}

/// The section's numbered lines renumbered 1..n in order. The lines above an insert keep their
/// numbers; the ones below shift by one.
fn renumber(lines: &mut [String], h: usize, end: usize) {
    let mut n = 0;
    for line in lines.iter_mut().take(end).skip(h + 1) {
        if let Some((start, stop)) = entry_prefix(line) {
            n += 1;
            *line = format!("{}{}.{}", &line[..start], n, &line[stop..]);
        }
    }
}

/// Places `line` under the month heading for `date`, creating the heading above the newest month
/// when it is missing and the month is newer, and refusing an older missing month. Returns the
/// new text, the month's name, and the line as it now stands.
fn place(
    lines: &mut Vec<String>,
    crlf: bool,
    log: &NoteLog,
    date: NaiveDate,
    line: String,
) -> Result<(String, String, String), String> {
    let start = region_start(lines);
    let (h_idx, ym) = headings(lines, start);
    let want = (date.year(), date.month());
    let title = month_title(date.month(), date.year());
    match ym.iter().position(|m| *m == want) {
        Some(pos) => {
            let h = h_idx[pos];
            let end = section_end(lines, h);
            let at = insert_after(lines, h, end, date, log);
            lines.insert(at, line);
            renumber(lines, h, end + 1);
            let written = lines[at].clone();
            Ok((join_lines(lines, crlf), title, written))
        }
        None => {
            // A missing month: newer than the newest heading goes above it, older is refused.
            match ym.first() {
                Some(first) if want <= *first => {
                    return Err(format!(
                        "Only the newest months are written here; {} {} is older than the newest section.",
                        title, date.year()
                    ));
                }
                _ => {}
            }
            let heading = format!("### {title}");
            let base = h_idx.first().copied().unwrap_or(start);
            lines.insert(base, heading);
            lines.insert(base + 1, String::new());
            lines.insert(base + 2, line);
            // A blank line separates this month from the section below it. At the end of the note
            // there is no section below, so no trailing blank is added and the note's own ending
            // (its final newline, or none) is kept as it was.
            let next = base + 3;
            if next < lines.len() && !is_blank(&lines[next]) {
                lines.insert(next, String::new());
            }
            let written = lines[base + 2].clone();
            Ok((join_lines(lines, crlf), title, written))
        }
    }
}

/// Adds one entry to the note's text: the entry's line goes under its month, the month's lines
/// stay in date order and renumbered. An entry already there word for word changes nothing and
/// answers `already`; the same date with different words is refused.
pub fn append(text: &str, log: &NoteLog, e: &Entry) -> Result<Edit, String> {
    check_fields(log, e)?;
    let e = prepared(log, e)?;
    let (mut lines, crlf) = split_lines(text);
    let start = region_start(&lines);
    let (h_idx, ym) = headings(&lines, start);
    let want = (e.date.year(), e.date.month());
    let title = month_title(e.date.month(), e.date.year());
    // The same date already in the month: the same words change nothing, different words refuse.
    if let Some(pos) = ym.iter().position(|m| *m == want) {
        let h = h_idx[pos];
        let end = section_end(&lines, h);
        for (i, parsed) in section_entries(&lines, h, end, log) {
            if let Some(pe) = parsed {
                if pe.date == e.date {
                    if pe.scores == e.scores && pe.title == e.title {
                        return Ok(Edit {
                            text: text.to_string(),
                            line: lines[i].clone(),
                            month: title,
                            already: true,
                        });
                    }
                    return Err(
                        "There is already an entry for that date; use correct to change it.".into(),
                    );
                }
            }
        }
    }
    let line = format_line(1, &e);
    let (text, month, written) = place(&mut lines, crlf, log, e.date, line)?;
    Ok(Edit {
        text,
        line: written,
        month,
        already: false,
    })
}

/// Corrects the newest entry (the highest date in the first month section that has entries):
/// its date, title or scores change, the old line goes, and the entry is written afresh under
/// its month. `from` guards against correcting a different entry than the one meant.
pub fn correct_latest(
    text: &str,
    log: &NoteLog,
    c: &Correction,
    today: NaiveDate,
) -> Result<Edit, String> {
    let original = text;
    let (mut lines, crlf) = split_lines(text);
    let start = region_start(&lines);
    let Some((old_idx, entry)) = latest_entry(&lines, start, log) else {
        return Err("There is no entry in the note to correct.".into());
    };
    if let Some(from) = c.from {
        if from != entry.date {
            return Err(format!(
                "The newest entry is {}, not {}, so nothing was changed.",
                entry.date.format("%Y-%m-%d"),
                from.format("%Y-%m-%d")
            ));
        }
    }
    let mut fixed = entry;
    if let Some(date) = c.date {
        fixed.date = date;
    }
    if let Some(title) = &c.title {
        fixed.title = if title.trim().is_empty() {
            None
        } else {
            Some(title.trim().to_string())
        };
    }
    if let Some(scores) = &c.scores {
        fixed.scores = scores.clone();
    }
    check_entry(log, &fixed, today)?;
    let fixed = prepared(log, &fixed)?;
    // The old line goes; when its section is left without entries, its heading and the blank
    // line under it go too.
    let (h_idx, _) = headings(&lines, start);
    let old_heading = h_idx.iter().rev().find(|&&h| h < old_idx).copied();
    lines.remove(old_idx);
    if let Some(h) = old_heading {
        let end = section_end(&lines, h);
        let has_lines = (h + 1..end).any(|i| entry_prefix(&lines[i]).is_some());
        if !has_lines {
            if end > h + 1 && is_blank(&lines[h + 1]) {
                lines.remove(h + 1);
            }
            lines.remove(h);
        }
    }
    let line = format_line(1, &fixed);
    let (text, month, written) = place(&mut lines, crlf, log, fixed.date, line)?;
    // A correction that changes nothing (the same words back) leaves the note as it was.
    let already = text == original;
    Ok(Edit {
        text,
        line: written,
        month,
        already,
    })
}

/// The newest month's heading and its entry lines, for the tool's `list`.
pub fn newest_month(text: &str, log: &NoteLog) -> Option<(String, Vec<String>)> {
    let (lines, _) = split_lines(text);
    let start = region_start(&lines);
    let (h_idx, ym) = headings(&lines, start);
    let h = *h_idx.first()?;
    let (y, m) = ym[0];
    let entries = (h + 1..section_end(&lines, h))
        .filter(|&i| parse_line(&lines[i], &log.people).is_some())
        .map(|i| lines[i].clone())
        .collect();
    Some((month_title(m, y), entries))
}

// ---- the tool -------------------------------------------------------------------------------

/// The host tool that edits the group's log note.
pub const NOTE_TOOL: &str = "app_telegram_group_note";

/// How large a note the tool reads and writes: 2 MiB.
const NOTE_MAX_BYTES: u64 = 2 * 1024 * 1024;

/// The reaction the host sets on the message an entry came from, once the entry is written.
const THUMBS_UP: &str = "\u{1F44D}";

/// The note's text: refused when the file is not there, is not regular text, or is over the cap.
/// The tool never creates the note.
fn read_note(path: &Path) -> Result<String, ToolError> {
    let bytes = helm_core::privfs::read_capped(path, NOTE_MAX_BYTES).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => ToolError::refused(
            "The note file is not there; its owner has to create it and set its path in Settings → Hub → Groups, so nothing was written.",
        ),
        std::io::ErrorKind::InvalidData => {
            ToolError::refused("The note is larger than 2 MiB, so nothing was written.")
        }
        _ => ToolError::refused(format!("The note could not be read: {e}")),
    })?;
    String::from_utf8(bytes)
        .map_err(|_| ToolError::refused("The note is not valid text, so nothing was written."))
}

/// The note's new text over it: a temp file beside it, written and flushed, then moved over the
/// note. The note keeps its own permissions — it is the owner's file, not one of Helm's private
/// ones, so it is never made owner-only.
fn write_note(path: &Path, text: &str) -> Result<(), ToolError> {
    let parent = path
        .parent()
        .ok_or_else(|| ToolError::refused("The note has no folder, so nothing was written."))?;
    let name = path
        .file_name()
        .ok_or_else(|| ToolError::refused("The note has no name, so nothing was written."))?;
    let temp = parent.join(format!(
        ".{}.{}.tmp",
        name.to_string_lossy(),
        uuid::Uuid::new_v4().simple()
    ));
    let written = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(ToolError::refused(format!(
            "The note could not be written: {e}"
        )));
    }
    // Moving the temp over the note is the step that may have happened.
    if let Err(e) = helm_platform::fs::replace_file(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(ToolError::maybe(format!(
            "The note could not be written: {e}"
        )));
    }
    Ok(())
}

/// A date argument as `YYYY-MM-DD`, or the refusal.
fn parse_day(v: Option<&Value>, what: &str) -> Result<Option<NaiveDate>, ToolError> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let bad = || {
                ToolError::refused(format!(
                    "{what} must be a date as YYYY-MM-DD, so nothing was written."
                ))
            };
            let s = v.as_str().ok_or_else(bad)?;
            NaiveDate::parse_from_str(s, "%Y-%m-%d")
                .map(Some)
                .map_err(|_| bad())
        }
    }
}

/// The scores argument as `{name: score}` pairs, or the refusal.
fn parse_scores(v: Option<&Value>) -> Result<Option<Vec<(String, f64)>>, ToolError> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let obj = v.as_object().ok_or_else(|| {
                ToolError::refused(
                    "scores must be an object of {\"Name\": score}, so nothing was written.",
                )
            })?;
            let mut out = Vec::with_capacity(obj.len());
            for (name, value) in obj {
                let score = value.as_f64().ok_or_else(|| {
                    ToolError::refused(format!(
                        "the score for {name} must be a number, so nothing was written."
                    ))
                })?;
                out.push((name.clone(), score));
            }
            Ok(Some(out))
        }
    }
}

/// One action over the note's text: the edit it makes, or the refusal.
#[allow(clippy::too_many_arguments)]
fn compute(
    action: &str,
    text: &str,
    log: &NoteLog,
    date: Option<NaiveDate>,
    from: Option<NaiveDate>,
    scores: Option<&[(String, f64)]>,
    title: Option<&str>,
    today: NaiveDate,
) -> Result<Edit, ToolError> {
    match action {
        "append" => {
            let date = date.ok_or_else(|| {
                ToolError::refused(
                    "append needs the entry's date as YYYY-MM-DD, so nothing was written.",
                )
            })?;
            let scores = scores.ok_or_else(|| {
                ToolError::refused(
                    "append needs a score for every person, as {\"Name\": score}, so nothing was written.",
                )
            })?;
            let entry = Entry {
                date,
                scores: scores.to_vec(),
                title: title.map(str::to_string),
            };
            // The date window lives in check_entry; append itself only checks the fields.
            check_entry(log, &entry, today).map_err(ToolError::refused)?;
            append(text, log, &entry).map_err(ToolError::refused)
        }
        "correct" => {
            if date.is_none() && title.is_none() && scores.is_none() {
                return Err(ToolError::refused(
                    "correct needs a date, a title or scores to change, so nothing was written.",
                ));
            }
            let c = Correction {
                from,
                date,
                title: title.map(str::to_string),
                scores: scores.map(|s| s.to_vec()),
            };
            correct_latest(text, log, &c, today).map_err(ToolError::refused)
        }
        _ => Err(ToolError::refused(
            "action must be append, correct or list, so nothing was written.",
        )),
    }
}

/// The thumbs-up on the message an entry came from, after the entry is written. `(reacted,
/// note)`: a failed reaction never undoes the write, and the note says what failed.
fn react_for_entry(
    ctx: &ToolCtx,
    person: &str,
    group: &crate::tg_groups::ChatGroup,
    message_id: i64,
) -> (bool, Option<String>) {
    let Some(line) = ctx.services.get::<crate::client::LineHandle>() else {
        return (
            false,
            Some(
                "The entry was written, but the thumbs-up could not be set: Helm has no line to the hub."
                    .into(),
            ),
        );
    };
    if line.state() != crate::client::LineState::Online {
        return (
            false,
            Some(
                "The entry was written, but the thumbs-up could not be set: Helm's line to the hub is not connected (Settings → Hub)."
                    .into(),
            ),
        );
    }
    // The tool runs on the blocking pool, which carries the app's runtime.
    let r = match tokio::runtime::Handle::try_current() {
        Ok(handle) => handle.block_on(crate::tg_groups::react_one(
            &line,
            person,
            &group.profile_id,
            &group.group_id,
            message_id,
            THUMBS_UP,
        )),
        Err(_) => Err(ToolError::refused(
            "Helm is still starting, so the thumbs-up was not set.",
        )),
    };
    match r {
        Ok(()) => (true, None),
        Err(e) => (
            false,
            Some(format!(
                "The entry was written, but the thumbs-up could not be set: {}",
                e.public
            )),
        ),
    }
}

/// `app_telegram_group_note`: keep the group's log note — append an entry, correct the newest
/// one, or list the newest month. Blocking: it reads and writes the note file, and waits on the
/// hub only for the thumbs-up after a written entry.
fn note_tool(ctx: &ToolCtx, a: Value) -> ToolResult {
    let action = a.get("action").and_then(Value::as_str).unwrap_or("");
    if !matches!(action, "append" | "correct" | "list") {
        return Err(ToolError::refused(
            "action must be append, correct or list, so nothing was written.",
        ));
    }
    let message_id = match a.get("messageId") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_i64().filter(|n| *n > 0).ok_or_else(|| {
            ToolError::refused(
                "messageId must be a message number from a message's header, so nothing was written.",
            )
        })?),
    };
    // The caller's group: its own chat, set up and on.
    let (chat, group, person) = crate::tg_groups::caller_group(ctx)?;
    if group.mode != crate::tg_groups::GroupMode::Capture {
        return Err(ToolError::refused(
            "Only a capture group keeps a log note, so nothing was written.",
        ));
    }
    let Some(log) = group.note_log.as_ref() else {
        return Err(ToolError::refused(
            "This group has no log note set up in Settings → Hub → Groups, so nothing was written.",
        ));
    };
    let path = Path::new(&log.path);
    if action == "list" {
        let text = read_note(path)?;
        let (month, lines) = match newest_month(&text, log) {
            Some((month, lines)) => (json!(month), json!(lines)),
            None => (Value::Null, json!([])),
        };
        return Ok(json!({
            "written": false,
            "already": false,
            "line": Value::Null,
            "month": month,
            "lines": lines,
            "reacted": false,
        }));
    }
    let title = match a.get("title") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_str()
                .ok_or_else(|| ToolError::refused("title must be text, so nothing was written."))?,
        ),
    };
    let date = parse_day(a.get("date"), "date")?;
    let from = parse_day(a.get("from"), "from")?;
    let scores = parse_scores(a.get("scores"))?;
    // Compute the edit, then write it, trying once more when the note changed underneath.
    let mut text = read_note(path)?;
    let mut retried = false;
    let edit = loop {
        let edit = compute(
            action,
            &text,
            log,
            date,
            from,
            scores.as_deref(),
            title,
            chrono::Local::now().date_naive(),
        )?;
        if edit.already {
            break edit;
        }
        let current = read_note(path)?;
        if current == text {
            break edit;
        }
        if retried {
            return Err(ToolError::refused(
                "The note changed while it was being written; nothing was changed.",
            ));
        }
        retried = true;
        text = current;
    };
    // The entry is in the note. A failed reaction never undoes the write.
    let mut out = json!({
        "written": !edit.already,
        "already": edit.already,
        "line": edit.line,
        "month": edit.month,
        "reacted": false,
    });
    if !edit.already {
        write_note(path, &edit.text)?;
        if let Some(id) = message_id {
            let (reacted, note) = react_for_entry(ctx, &person, &chat, id);
            out["reacted"] = json!(reacted);
            if let Some(note) = note {
                out["note"] = json!(note);
            }
        }
    }
    Ok(out)
}

/// The `app_telegram_group_note` host tool. It edits a file on this PC and waits on the hub only
/// for the thumbs-up, so it runs on the blocking pool and holds its own lock.
pub fn register_host_tools(r: &mut HostToolRegistry) {
    r.blocking(
        ToolSpec::write(
            NOTE_TOOL,
            "Keep this group's log note: the markdown file the owner set up in Settings → Hub → \
             Groups. append: one entry — date (YYYY-MM-DD), a score for every person, and an \
             optional title. correct: change the newest entry's date, title or scores (from: the \
             date it is expected to have). list: the newest month's heading and its lines. The \
             note is never created, and never leaves this PC. When an entry is written and \
             messageId names the message it came from, Helm puts a thumbs-up on that message. \
             Answers {written, already, line, month, reacted}; list answers the month and its \
             lines; note: anything not done. Only a capture group's own chat may call it.",
            json!({
                "type": "object",
                "properties": {
                    "action": { "enum": ["append", "correct", "list"] },
                    "date": { "type": "string" },
                    "scores": { "type": "object" },
                    "title": { "type": "string", "maxLength": 80 },
                    "from": { "type": "string" },
                    "messageId": { "type": "integer", "minimum": 1 }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        )
        .self_locking()
        .timeout_ms(35_000),
        note_tool,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small note with a fenced block, two months and made-up people.
    const NOTE: &str = "```dataviewjs\nconst data = [];\n```\n\n### December 2026\n\n1. [[2026-12-02, Wed]]: Ana 1; Ben 0.5; Early\n2. [[2026-12-09, Wed]]: Ana 0.5; Ben 1; Mid\n\n### November 2026\n\n1. [[2026-11-05, Thu]]: Ana 1; Ben 1; Old\n";
    /// The same shape, but the newest month holds a single entry.
    const ONE_EACH: &str = "```\n```\n\n### December 2026\n\n1. [[2026-12-20, Sun]]: Ana 1; Ben 1; Only\n\n### November 2026\n\n1. [[2026-11-05, Thu]]: Ana 1; Ben 1; Old\n";

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    fn team() -> NoteLog {
        NoteLog {
            path: "notes/team.md".into(),
            people: vec!["Ana".into(), "Ben".into()],
            scores: vec![0.0, 0.5, 1.0],
        }
    }

    fn ent(date: NaiveDate, scores: &[(&str, f64)], title: Option<&str>) -> Entry {
        Entry {
            date,
            scores: scores.iter().map(|(n, v)| ((*n).to_string(), *v)).collect(),
            title: title.map(str::to_string),
        }
    }

    /// What a row of the table expects: the line and month written, nothing changed, or a refusal
    /// holding these words.
    enum Want {
        Written(&'static str, &'static str),
        Already,
        Refused(&'static str),
    }

    /// One row: what it checks, the edit over which note, and what it must answer.
    type EditCase<'a> = (
        &'a str,
        Box<dyn Fn(&NoteLog, NaiveDate) -> Result<Edit, String>>,
        Want,
    );

    #[test]
    fn the_log_note_editor_places_entries_and_refuses_what_it_must() {
        let today = d(2026, 12, 23);
        let cases: Vec<EditCase> = vec![
            (
                "an in-order append lands at the end of its month",
                Box::new(|log, _| {
                    append(
                        NOTE,
                        log,
                        &ent(d(2026, 12, 19), &[("Ana", 1.0), ("Ben", 1.0)], Some("Late")),
                    )
                }),
                Want::Written(
                    "3. [[2026-12-19, Sat]]: Ana 1; Ben 1; Late",
                    "December 2026",
                ),
            ),
            (
                "an out-of-order append renumbers the lines below it",
                Box::new(|log, _| {
                    append(
                        NOTE,
                        log,
                        &ent(d(2026, 12, 5), &[("Ana", 0.5), ("Ben", 1.0)], Some("Fifth")),
                    )
                }),
                Want::Written(
                    "2. [[2026-12-05, Sat]]: Ana 0.5; Ben 1; Fifth",
                    "December 2026",
                ),
            ),
            (
                "an entry with no title",
                Box::new(|log, _| {
                    append(
                        NOTE,
                        log,
                        &ent(d(2026, 12, 20), &[("Ana", 1.0), ("Ben", 1.0)], None),
                    )
                }),
                Want::Written("3. [[2026-12-20, Sun]]: Ana 1; Ben 1", "December 2026"),
            ),
            (
                "a zero score prints without a decimal",
                Box::new(|log, _| {
                    append(
                        NOTE,
                        log,
                        &ent(d(2026, 12, 21), &[("Ana", 0.0), ("Ben", 0.5)], None),
                    )
                }),
                Want::Written("3. [[2026-12-21, Mon]]: Ana 0; Ben 0.5", "December 2026"),
            ),
            (
                "scores print in the configured order however they come",
                Box::new(|log, _| {
                    append(
                        NOTE,
                        log,
                        &ent(d(2026, 12, 21), &[("Ben", 0.5), ("Ana", 1.0)], None),
                    )
                }),
                Want::Written("3. [[2026-12-21, Mon]]: Ana 1; Ben 0.5", "December 2026"),
            ),
            (
                "an append into an older month that is already there",
                Box::new(|log, _| {
                    append(
                        NOTE,
                        log,
                        &ent(
                            d(2026, 11, 20),
                            &[("Ana", 0.5), ("Ben", 1.0)],
                            Some("Later"),
                        ),
                    )
                }),
                Want::Written(
                    "2. [[2026-11-20, Fri]]: Ana 0.5; Ben 1; Later",
                    "November 2026",
                ),
            ),
            (
                "a newer missing month goes above the newest one",
                Box::new(|log, _| {
                    append(
                        NOTE,
                        log,
                        &ent(
                            d(2027, 1, 5),
                            &[("Ana", 1.0), ("Ben", 1.0)],
                            Some("New year"),
                        ),
                    )
                }),
                Want::Written(
                    "1. [[2027-01-05, Tue]]: Ana 1; Ben 1; New year",
                    "January 2027",
                ),
            ),
            (
                "an older missing month is refused",
                Box::new(|log, _| {
                    append(
                        NOTE,
                        log,
                        &ent(d(2026, 9, 15), &[("Ana", 1.0), ("Ben", 1.0)], None),
                    )
                }),
                Want::Refused("Only the newest months are written here"),
            ),
            (
                "the same words already there change nothing",
                Box::new(|log, _| {
                    append(
                        NOTE,
                        log,
                        &ent(d(2026, 12, 9), &[("Ana", 0.5), ("Ben", 1.0)], Some("Mid")),
                    )
                }),
                Want::Already,
            ),
            (
                "the same date with different words is refused",
                Box::new(|log, _| {
                    append(
                        NOTE,
                        log,
                        &ent(
                            d(2026, 12, 9),
                            &[("Ana", 1.0), ("Ben", 1.0)],
                            Some("Changed"),
                        ),
                    )
                }),
                Want::Refused("already an entry for that date"),
            ),
            (
                "a correction moves the date inside the month",
                Box::new(|log, today| {
                    correct_latest(
                        NOTE,
                        log,
                        &Correction {
                            date: Some(d(2026, 12, 14)),
                            ..Default::default()
                        },
                        today,
                    )
                }),
                Want::Written(
                    "2. [[2026-12-14, Mon]]: Ana 0.5; Ben 1; Mid",
                    "December 2026",
                ),
            ),
            (
                "a correction clears the title",
                Box::new(|log, today| {
                    correct_latest(
                        NOTE,
                        log,
                        &Correction {
                            title: Some(String::new()),
                            ..Default::default()
                        },
                        today,
                    )
                }),
                Want::Written("2. [[2026-12-09, Wed]]: Ana 0.5; Ben 1", "December 2026"),
            ),
            (
                "a correction changes the scores",
                Box::new(|log, today| {
                    correct_latest(
                        NOTE,
                        log,
                        &Correction {
                            scores: Some(vec![("Ana".to_string(), 0.0), ("Ben".to_string(), 0.5)]),
                            ..Default::default()
                        },
                        today,
                    )
                }),
                Want::Written(
                    "2. [[2026-12-09, Wed]]: Ana 0; Ben 0.5; Mid",
                    "December 2026",
                ),
            ),
            (
                "a correction guarded by the date it expects",
                Box::new(|log, today| {
                    correct_latest(
                        NOTE,
                        log,
                        &Correction {
                            from: Some(d(2026, 12, 9)),
                            title: Some("Changed".into()),
                            ..Default::default()
                        },
                        today,
                    )
                }),
                Want::Written(
                    "2. [[2026-12-09, Wed]]: Ana 0.5; Ben 1; Changed",
                    "December 2026",
                ),
            ),
            (
                "a correction whose guard does not match is refused",
                Box::new(|log, today| {
                    correct_latest(
                        NOTE,
                        log,
                        &Correction {
                            from: Some(d(2026, 12, 2)),
                            title: Some("Changed".into()),
                            ..Default::default()
                        },
                        today,
                    )
                }),
                Want::Refused("The newest entry is 2026-12-09, not 2026-12-02"),
            ),
            (
                "a correction that changes nothing",
                Box::new(|log, today| {
                    correct_latest(
                        NOTE,
                        log,
                        &Correction {
                            title: Some("Mid".into()),
                            ..Default::default()
                        },
                        today,
                    )
                }),
                Want::Already,
            ),
            (
                "a title holding a colon is refused",
                Box::new(|log, _| {
                    append(
                        NOTE,
                        log,
                        &ent(d(2026, 12, 19), &[("Ana", 1.0), ("Ben", 1.0)], Some("a: b")),
                    )
                }),
                Want::Refused("The title cannot hold : ; [ or ]."),
            ),
            (
                "a title holding a semicolon is refused",
                Box::new(|log, _| {
                    append(
                        NOTE,
                        log,
                        &ent(d(2026, 12, 19), &[("Ana", 1.0), ("Ben", 1.0)], Some("a; b")),
                    )
                }),
                Want::Refused("The title cannot hold : ; [ or ]."),
            ),
            (
                "a title over eighty characters is refused",
                Box::new(|log, _| {
                    let long = "x".repeat(81);
                    append(
                        NOTE,
                        log,
                        &ent(d(2026, 12, 19), &[("Ana", 1.0), ("Ben", 1.0)], Some(&long)),
                    )
                }),
                Want::Refused("The title is at most 80 characters."),
            ),
            (
                "a title with a line break is refused",
                Box::new(|log, _| {
                    append(
                        NOTE,
                        log,
                        &ent(d(2026, 12, 19), &[("Ana", 1.0), ("Ben", 1.0)], Some("a\nb")),
                    )
                }),
                Want::Refused("line break"),
            ),
            (
                "a score the note does not allow is refused",
                Box::new(|log, _| {
                    append(
                        NOTE,
                        log,
                        &ent(d(2026, 12, 19), &[("Ana", 0.7), ("Ben", 1.0)], None),
                    )
                }),
                Want::Refused("Ana's score 0.7 is not one this note allows (0, 0.5, 1)."),
            ),
            (
                "a name the note does not keep is refused",
                Box::new(|log, _| {
                    append(
                        NOTE,
                        log,
                        &ent(d(2026, 12, 19), &[("Ana", 1.0), ("Carl", 0.5)], None),
                    )
                }),
                Want::Refused("Carl is not one of the people this note keeps (Ana, Ben)."),
            ),
            (
                "a missing person is refused",
                Box::new(|log, _| append(NOTE, log, &ent(d(2026, 12, 19), &[("Ana", 1.0)], None))),
                Want::Refused("The entry needs a score for every person (Ana, Ben)."),
            ),
            (
                "a date after tomorrow is refused",
                Box::new(|log, today| {
                    correct_latest(
                        NOTE,
                        log,
                        &Correction {
                            date: Some(d(2026, 12, 25)),
                            ..Default::default()
                        },
                        today,
                    )
                }),
                Want::Refused("The date 2026-12-25 is after tomorrow"),
            ),
            (
                "a date more than sixty days back is refused",
                Box::new(|log, today| {
                    correct_latest(
                        NOTE,
                        log,
                        &Correction {
                            date: Some(d(2026, 10, 1)),
                            ..Default::default()
                        },
                        today,
                    )
                }),
                Want::Refused("more than 60 days back"),
            ),
            (
                "a note with no entry has nothing to correct",
                Box::new(|log, today| {
                    correct_latest(
                        "```\nx\n```\n",
                        log,
                        &Correction {
                            title: Some("x".into()),
                            ..Default::default()
                        },
                        today,
                    )
                }),
                Want::Refused("There is no entry in the note to correct."),
            ),
        ];
        for (what, run, want) in cases {
            let log = team();
            let got = run(&log, today);
            match want {
                Want::Written(line, month) => {
                    let e = got.unwrap_or_else(|err| panic!("{what}: {err}"));
                    assert_eq!(
                        (e.line.as_str(), e.month.as_str(), e.already),
                        (line, month, false),
                        "{what}"
                    );
                }
                Want::Already => {
                    let e = got.unwrap_or_else(|err| panic!("{what}: {err}"));
                    assert!(e.already, "{what}");
                    assert_eq!(e.text, NOTE, "{what}");
                }
                Want::Refused(words) => {
                    let err = got
                        .err()
                        .unwrap_or_else(|| panic!("{what}: expected a refusal"));
                    assert!(err.contains(words), "{what}: the refusal was {err:?}");
                }
            }
        }
    }

    #[test]
    fn the_editor_keeps_the_notes_own_shape() {
        let log = team();
        // A newer month goes above the newest one, under the fenced block.
        let e = append(
            NOTE,
            &log,
            &ent(
                d(2027, 1, 5),
                &[("Ana", 1.0), ("Ben", 1.0)],
                Some("New year"),
            ),
        )
        .unwrap();
        assert_eq!(
            e.text,
            "```dataviewjs\nconst data = [];\n```\n\n### January 2027\n\n1. [[2027-01-05, Tue]]: Ana 1; Ben 1; New year\n\n### December 2026\n\n1. [[2026-12-02, Wed]]: Ana 1; Ben 0.5; Early\n2. [[2026-12-09, Wed]]: Ana 0.5; Ben 1; Mid\n\n### November 2026\n\n1. [[2026-11-05, Thu]]: Ana 1; Ben 1; Old\n"
        );
        // A correction that empties the newest month takes its heading and the blank under it.
        let e = correct_latest(
            ONE_EACH,
            &log,
            &Correction {
                date: Some(d(2026, 11, 20)),
                ..Default::default()
            },
            d(2026, 12, 23),
        )
        .unwrap();
        // The emptied month's heading and the blank under it go; the blank that separated it from
        // the next month stays, so a double blank is left there (the plan's literal rule).
        assert_eq!(
            e.text,
            "```\n```\n\n\n### November 2026\n\n1. [[2026-11-05, Thu]]: Ana 1; Ben 1; Old\n2. [[2026-11-20, Fri]]: Ana 1; Ben 1; Only\n"
        );
        // A correction into another month that still has entries keeps its heading.
        let e = correct_latest(
            NOTE,
            &log,
            &Correction {
                date: Some(d(2026, 11, 20)),
                ..Default::default()
            },
            d(2026, 12, 23),
        )
        .unwrap();
        assert!(e
            .text
            .contains("### December 2026\n\n1. [[2026-12-02, Wed]]"));
        assert!(e
            .text
            .contains("2. [[2026-11-20, Fri]]: Ana 0.5; Ben 1; Mid"));
        // CRLF in, CRLF out, and a note without a trailing newline keeps none.
        let crlf = NOTE.replace('\n', "\r\n");
        let e = append(
            &crlf,
            &log,
            &ent(d(2026, 12, 19), &[("Ana", 1.0), ("Ben", 1.0)], None),
        )
        .unwrap();
        assert!(e.text.ends_with("\r\n"), "CRLF note keeps its ending");
        assert!(
            !e.text.replace("\r\n", "").contains('\n'),
            "no stray line endings"
        );
        let no_end = NOTE.strip_suffix('\n').unwrap();
        let e = append(
            no_end,
            &log,
            &ent(d(2026, 11, 20), &[("Ana", 1.0), ("Ben", 1.0)], None),
        )
        .unwrap();
        assert!(!e.text.ends_with('\n'), "no trailing newline added");
        // A note without a fence starts its region at the top; front matter is skipped, and a
        // heading inside it is not one of the note's months.
        let plain = "### November 2026\n\n1. [[2026-11-05, Thu]]: Ana 1; Ben 1; Old\n";
        let e = append(
            plain,
            &log,
            &ent(d(2026, 11, 20), &[("Ana", 1.0), ("Ben", 1.0)], None),
        )
        .unwrap();
        assert_eq!(e.line, "2. [[2026-11-20, Fri]]: Ana 1; Ben 1");
        let front = "---\n### January 1999\n---\n\n### December 2026\n\n1. [[2026-12-02, Wed]]: Ana 1; Ben 1; Early\n";
        let e = append(
            front,
            &log,
            &ent(d(2026, 12, 19), &[("Ana", 1.0), ("Ben", 1.0)], None),
        )
        .unwrap();
        assert_eq!(e.month, "December 2026");
        assert_eq!(e.line, "2. [[2026-12-19, Sat]]: Ana 1; Ben 1");
        assert_eq!(newest_month(front, &log).unwrap().0, "December 2026");
        // A note with a fence but no month gets its first heading right under the fence.
        let bare = "```\nx\n```\n";
        let e = append(
            bare,
            &log,
            &ent(d(2026, 12, 19), &[("Ana", 1.0), ("Ben", 1.0)], None),
        )
        .unwrap();
        assert_eq!(
            e.text,
            "```\nx\n```\n### December 2026\n\n1. [[2026-12-19, Sat]]: Ana 1; Ben 1\n"
        );
        // The newest month lists its heading and its lines.
        let (month, lines) = newest_month(NOTE, &log).unwrap();
        assert_eq!(month, "December 2026");
        assert_eq!(lines.len(), 2);
        // A note with no month heading has no newest month; a heading with no entry under it lists
        // the heading and no lines.
        assert!(newest_month("```\nx\n```\n", &log).is_none());
        assert!(newest_month("", &log).is_none());
        assert_eq!(
            newest_month("```\nx\n```\n\n### December 2026\n\n", &log)
                .unwrap()
                .1
                .len(),
            0
        );
    }

    #[test]
    fn format_line_and_parse_line_agree() {
        let log = team();
        let people = &log.people;
        // A formatted line parses back to the same entry, day name and all.
        let e = ent(
            d(2026, 12, 18),
            &[("Ana", 1.0), ("Ben", 0.5)],
            Some("Short title"),
        );
        let line = format_line(3, &e);
        assert_eq!(line, "3. [[2026-12-18, Fri]]: Ana 1; Ben 0.5; Short title");
        let (n, back) = parse_line(&line, people).unwrap();
        assert_eq!(n, 3);
        assert_eq!(back, e);
        // Loose spacing and a title the note's own view would choke on still parse.
        let (n, back) =
            parse_line("12. [[2026-12-18, Fri]]: Ana  1; Ben 0.5; a: b", people).unwrap();
        assert_eq!(n, 12);
        assert_eq!(back.date, d(2026, 12, 18));
        assert_eq!(back.title.as_deref(), Some("a: b"));
        // Scores come back in the configured order, and a trailing empty title is no title.
        let (_, back) = parse_line("1. [[2026-12-18, Fri]]: Ben 0.5; Ana 1; ", people).unwrap();
        assert_eq!(
            back.scores,
            vec![("Ana".to_string(), 1.0), ("Ben".to_string(), 0.5)]
        );
        assert_eq!(back.title, None);
        // What is not one of the note's lines parses as nothing.
        assert!(parse_line("not a line", people).is_none());
        assert!(parse_line("1. [[2026-13-40, Fri]]: Ana 1; Ben 1", people).is_none());
        assert!(parse_line("1. [[2026-12-18, Fri]]: Ana 1; Carl 1", people).is_none());
        assert!(parse_line("1. [[2026-12-18, Fri]]: Ana one; Ben 1", people).is_none());
        assert!(parse_line("- [[2026-12-18, Fri]]: Ana 1; Ben 1", people).is_none());
    }
}

// ---- the tool, end to end over a real note file ------------------------------------------------

#[cfg(test)]
mod tool_tests {
    use super::*;
    use crate::telegram::{self, ActiveTag};
    use crate::tg_groups::{self, GroupMode, TelegramGroup};
    use helm_core::db::Database;
    use helm_hosttools::CallOrigin;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    fn db_at(dir: &Path) -> Arc<Database> {
        let mut reg = helm_core::db::MigrationRegistry::new();
        helm_chats::register_migrations(&mut reg);
        helm_consent::register_migrations(&mut reg);
        helm_profiles::register_migrations(&mut reg);
        helm_devices::register_migrations(&mut reg);
        Arc::new(Database::open(&dir.join("t.sqlite3"), &reg).unwrap())
    }

    /// A capture group that keeps a log note, its own tagged chat, a scratch note file, and a
    /// context for that chat. The line starts down; `up` is what would be sent to the hub.
    struct Env {
        _dir: tempfile::TempDir,
        pdir: PathBuf,
        db: Arc<Database>,
        pid: String,
        gid: String,
        note: PathBuf,
        ctx: ToolCtx,
        line: Arc<crate::client::LineHandle>,
        up: tokio::sync::mpsc::UnboundedReceiver<(u64, Value)>,
    }

    fn env() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let profile = helm_core::profile::Profile::open(&dir.path().join("prof")).unwrap();
        let pdir = profile.dir.clone();
        let db = db_at(dir.path());
        let pid = db
            .write(|tx| {
                helm_profiles::store::link_home_to_person(tx, "person-p", "Sam", 1)
                    .map_err(|e| rusqlite::Error::InvalidParameterName(e.message()))
            })
            .unwrap()
            .id;
        let gid = "-100200";
        let note = dir.path().join("note.md");
        std::fs::write(&note, "```\n```\n").unwrap();
        let group = TelegramGroup {
            group_id: gid.into(),
            name: "Team".into(),
            mode: GroupMode::Capture,
            instructions: String::new(),
            enabled: true,
            memory_and_board: false,
            note_log: Some(NoteLog {
                path: note.to_string_lossy().into_owned(),
                people: vec!["Ana".into(), "Ben".into()],
                scores: vec![0.0, 0.5, 1.0],
            }),
        };
        tg_groups::save_groups(&tg_groups::groups_path(&pdir, &pid), &[group]).unwrap();
        let gfolder = tg_groups::folder(&pdir, &pid, gid)
            .to_string_lossy()
            .into_owned();
        let chat = db
            .write(|tx| helm_chats::store::create_chat(tx, &gfolder, None, None, 1))
            .unwrap();
        telegram::save_tag(
            &tg_groups::tag_path(&pdir, &pid, gid),
            Some(&ActiveTag {
                chat_id: chat.clone(),
                started_at: 1,
                tokens_at_start: 0,
                gate_tokens: 0,
            }),
        )
        .unwrap();
        let (line, up) = crate::client::LineHandle::detached_for_tests();
        let mut services = helm_ipc::Services::new();
        services.insert(Arc::new(profile));
        services.insert(db.clone());
        services.insert(line.clone());
        let services = Arc::new(services);
        let ctx = ToolCtx {
            caller_chat_id: chat,
            is_child: false,
            tool_call_id: None,
            origin: CallOrigin::Agent,
            services,
            events: Arc::new(helm_ipc::NullSink),
            ops: None,
        };
        Env {
            _dir: dir,
            pdir,
            db,
            pid,
            gid: gid.into(),
            note,
            ctx,
            line,
            up,
        }
    }

    /// A day two days back, and another day in the same month, so a correction never crosses a
    /// month boundary the note would refuse.
    fn days() -> (NaiveDate, NaiveDate) {
        let today = chrono::Local::now().date_naive();
        let d = today - chrono::Duration::days(2);
        let d2 = if d.day() > 1 {
            d - chrono::Duration::days(1)
        } else {
            d + chrono::Duration::days(1)
        };
        (d, d2)
    }

    fn refused(r: ToolResult, says: &str) {
        let e = r.expect_err(says).text();
        assert!(e.contains(says), "{e} lacks {says}");
        assert!(e.contains("Nothing changed"), "{e}");
    }

    #[test]
    fn the_note_tool_keeps_the_groups_log_note() {
        let e = env();
        let (d, d2) = days();
        let ds = d.format("%Y-%m-%d").to_string();
        let month = d.format("%B %Y").to_string();
        let scores = json!({"Ana": 1, "Ben": 0.5});
        // An append makes the month's heading and the entry under it.
        let out = note_tool(
            &e.ctx,
            json!({"action": "append", "date": ds, "scores": scores.clone(), "title": "Meet"}),
        )
        .unwrap();
        assert_eq!(out["written"], json!(true));
        assert_eq!(out["already"], json!(false));
        assert_eq!(out["month"], json!(month));
        assert_eq!(out["reacted"], json!(false));
        let expect = format_line(
            1,
            &Entry {
                date: d,
                scores: vec![("Ana".into(), 1.0), ("Ben".into(), 0.5)],
                title: Some("Meet".into()),
            },
        );
        assert_eq!(out["line"], json!(expect));
        let text = std::fs::read_to_string(&e.note).unwrap();
        assert!(text.contains(&format!("### {month}")), "{text}");
        assert!(text.contains(&expect), "{text}");
        // The same entry again changes nothing.
        let out = note_tool(
            &e.ctx,
            json!({"action": "append", "date": ds, "scores": scores.clone(), "title": "Meet"}),
        )
        .unwrap();
        assert_eq!(out["written"], json!(false));
        assert_eq!(out["already"], json!(true));
        assert_eq!(std::fs::read_to_string(&e.note).unwrap(), text);
        // The same date with different words is refused.
        refused(
            note_tool(
                &e.ctx,
                json!({"action": "append", "date": ds, "scores": json!({"Ana": 0, "Ben": 1})}),
            ),
            "already an entry for that date",
        );
        // A correction moves the date within the month.
        let out = note_tool(
            &e.ctx,
            json!({"action": "correct", "date": d2.format("%Y-%m-%d").to_string()}),
        )
        .unwrap();
        assert_eq!(out["written"], json!(true));
        let text = std::fs::read_to_string(&e.note).unwrap();
        assert!(text.contains(&d2.format("%Y-%m-%d").to_string()), "{text}");
        assert!(!text.contains(&ds), "{text}");
        // An entry for a month the note already has goes under its heading, not under a second
        // one. The correction above moved the only entry off `d`, so `d` is free to go back in.
        let out = note_tool(
            &e.ctx,
            json!({"action": "append", "date": ds, "scores": scores.clone(), "title": "Again"}),
        )
        .unwrap();
        assert_eq!(out["written"], json!(true));
        let text = std::fs::read_to_string(&e.note).unwrap();
        assert_eq!(text.matches(&format!("### {month}")).count(), 1, "{text}");
        // The newest month lists its heading and both of its lines.
        let out = note_tool(&e.ctx, json!({"action": "list"})).unwrap();
        assert_eq!(out["written"], json!(false));
        assert_eq!(out["month"], json!(month));
        assert_eq!(out["lines"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn the_note_tool_refuses_everything_but_its_groups_chat() {
        let e = env();
        let (d, _) = days();
        let ds = d.format("%Y-%m-%d").to_string();
        let scores = json!({"Ana": 1, "Ben": 0.5});
        // A chat that is not the group's own.
        let stray =
            e.db.write(|tx| helm_chats::store::create_chat(tx, "C:/work/other", None, None, 1))
                .unwrap();
        let ctx = ToolCtx {
            caller_chat_id: stray,
            ..e.ctx.clone()
        };
        refused(
            note_tool(&ctx, json!({"action": "list"})),
            tg_groups::NOT_A_GROUP,
        );
        // Bad arguments, before anything else.
        refused(
            note_tool(&e.ctx, json!({"action": "rewrite"})),
            "action must be append, correct or list",
        );
        refused(
            note_tool(&e.ctx, json!({"action": "list", "messageId": 0})),
            "messageId must be",
        );
        // append needs a date and a score for every person.
        refused(
            note_tool(
                &e.ctx,
                json!({"action": "append", "scores": scores.clone()}),
            ),
            "append needs the entry's date",
        );
        refused(
            note_tool(&e.ctx, json!({"action": "append", "date": ds})),
            "append needs a score for every person",
        );
        refused(
            note_tool(
                &e.ctx,
                json!({"action": "append", "date": "last Tuesday", "scores": scores.clone()}),
            ),
            "date must be a date as YYYY-MM-DD",
        );
        // A score the note does not allow, and a person it does not keep.
        refused(
            note_tool(
                &e.ctx,
                json!({"action": "append", "date": ds, "scores": json!({"Ana": 0.7, "Ben": 1})}),
            ),
            "is not one this note allows",
        );
        refused(
            note_tool(
                &e.ctx,
                json!({"action": "append", "date": ds, "scores": json!({"Ana": 1, "Carl": 0.5})}),
            ),
            "is not one of the people",
        );
        // A date outside the window, and a correction with nothing to change.
        let old = (chrono::Local::now().date_naive() - chrono::Duration::days(70))
            .format("%Y-%m-%d")
            .to_string();
        refused(
            note_tool(
                &e.ctx,
                json!({"action": "append", "date": old, "scores": scores.clone()}),
            ),
            "more than 60 days back",
        );
        refused(
            note_tool(&e.ctx, json!({"action": "correct"})),
            "correct needs a date, a title or scores",
        );
        // The group's own file, re-saved for the group-state cases.
        let gpath = tg_groups::groups_path(&e.pdir, &e.pid);
        let noted = NoteLog {
            path: e.note.to_string_lossy().into_owned(),
            people: vec!["Ana".into(), "Ben".into()],
            scores: vec![0.0, 0.5, 1.0],
        };
        let base = |mode, note_log, enabled| TelegramGroup {
            group_id: e.gid.clone(),
            name: "Team".into(),
            mode,
            instructions: String::new(),
            enabled,
            memory_and_board: false,
            note_log,
        };
        // The group turned off.
        tg_groups::save_groups(
            &gpath,
            &[base(GroupMode::Capture, Some(noted.clone()), false)],
        )
        .unwrap();
        refused(note_tool(&e.ctx, json!({"action": "list"})), "turned off");
        // A group that is not in capture mode keeps no log note.
        tg_groups::save_groups(&gpath, &[base(GroupMode::Mention, None, true)]).unwrap();
        refused(
            note_tool(&e.ctx, json!({"action": "list"})),
            "Only a capture group keeps a log note",
        );
        // A capture group with no log note set up.
        tg_groups::save_groups(&gpath, &[base(GroupMode::Capture, None, true)]).unwrap();
        refused(
            note_tool(&e.ctx, json!({"action": "list"})),
            "no log note set up",
        );
        // The note file is not there: refused, and never created.
        tg_groups::save_groups(&gpath, &[base(GroupMode::Capture, Some(noted), true)]).unwrap();
        std::fs::remove_file(&e.note).unwrap();
        refused(
            note_tool(&e.ctx, json!({"action": "list"})),
            "The note file is not there",
        );
        assert!(!e.note.exists(), "the note was never created");
    }

    #[test]
    fn the_thumbs_up_comes_only_after_a_write() {
        let e = env();
        let (d, _) = days();
        let ds = d.format("%Y-%m-%d").to_string();
        let scores = json!({"Ana": 1, "Ben": 0.5});
        // No message number: no reaction is even asked for.
        let out = note_tool(
            &e.ctx,
            json!({"action": "append", "date": ds, "scores": scores.clone()}),
        )
        .unwrap();
        assert_eq!(out["written"], json!(true));
        assert_eq!(out["reacted"], json!(false));
        assert!(out.get("note").is_none(), "{out}");
        // The line is down: the entry is written, the thumbs-up is not set, and the note says so.
        let out = note_tool(
            &e.ctx,
            json!({"action": "correct", "title": "Moved", "messageId": 5}),
        )
        .unwrap();
        assert_eq!(out["written"], json!(true));
        assert_eq!(out["reacted"], json!(false));
        assert!(
            out["note"].as_str().unwrap().contains("not connected"),
            "{out}"
        );
        let text = std::fs::read_to_string(&e.note).unwrap();
        assert!(text.contains("Moved"), "{text}");
        // An entry already there gets no reaction however the message went.
        let out = note_tool(
            &e.ctx,
            json!({"action": "append", "date": ds, "scores": scores, "title": "Moved"}),
        )
        .unwrap();
        assert_eq!(out["already"], json!(true));
        assert_eq!(out["written"], json!(false));
        assert_eq!(out["reacted"], json!(false));
        assert!(out.get("note").is_none(), "{out}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_written_entry_gets_its_thumbs_up_on_the_message() {
        let mut e = env();
        e.line.set_online_for_tests();
        let (d, _) = days();
        let ds = d.format("%Y-%m-%d").to_string();
        let seen = ds.clone();
        let ctx = e.ctx.clone();
        let call = tokio::task::spawn_blocking(move || {
            note_tool(
                &ctx,
                json!({"action": "append", "date": ds, "scores": json!({"Ana": 1, "Ben": 0.5}), "messageId": 5}),
            )
        });
        let (_, frame) = tokio::time::timeout(Duration::from_secs(5), e.up.recv())
            .await
            .expect("a frame within five seconds")
            .expect("the frame");
        call.abort();
        assert_eq!(
            (
                frame["type"].as_str(),
                frame["op"].as_str(),
                frame["personId"].as_str(),
                frame["groupId"].as_str(),
                frame["messageId"].as_i64(),
                frame["emoji"].as_str()
            ),
            (
                Some("tg_group"),
                Some("react"),
                Some("person-p"),
                Some("-100200"),
                Some(5),
                Some("\u{1F44D}")
            )
        );
        // The entry is on disk whatever the hub says about the reaction.
        let text = std::fs::read_to_string(&e.note).unwrap();
        assert!(text.contains(&seen), "{text}");
    }
}
