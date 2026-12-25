//! Reading a refusal: which plan window Claude says is used up, and when it opens again.
//!
//! The words are Claude Code's own ("You've hit your weekly limit · resets Dec 29, 12pm
//! (Europe/Paris)"). They only fill in for the event a chat's worker forwards, which names the
//! window and the time as data; a sentence that cannot be read still counts as a refusal of the
//! five-hour window, with its time left open.

use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveTime, TimeZone, Timelike};
use helm_core::plan_limits::Window;

/// What a refusal's sentence says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Said {
    pub window: Window,
    /// The model family the limit is for, when it is not the whole plan's.
    pub model: Option<String>,
    pub until: Option<i64>,
}

const FAMILIES: [&str; 4] = ["opus", "sonnet", "haiku", "fable"];
const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
/// A time just gone by is this window's end, not tomorrow's.
const JUST_NOW_MIN: i64 = 15;

/// Read a refusal said at `now`. Its times are in the computer's own time zone.
pub fn read<Tz: TimeZone>(error: &str, now: &DateTime<Tz>) -> Said {
    let e = error.to_lowercase();
    let head = e.split("resets").next().unwrap_or(&e);
    let window = if head.contains("week") || head.contains("7-day") {
        // "Your monthly spend limit … your session limit resets" names the session last.
        match (head.rfind("week"), head.rfind("session")) {
            (Some(w), Some(s)) if s > w => Window::FiveHour,
            _ => Window::Week,
        }
    } else {
        Window::FiveHour
    };
    let model = FAMILIES
        .iter()
        .find(|f| head.contains(&format!("{f} ")))
        .map(|f| (*f).to_owned());
    Said {
        window,
        model,
        until: e
            .rfind("resets ")
            .and_then(|i| when(&e[i + "resets ".len()..], now)),
    }
}

/// "4:40am", "12pm", "19:30", or one of these after a month and a day, as Unix ms.
fn when<Tz: TimeZone>(text: &str, now: &DateTime<Tz>) -> Option<i64> {
    let text = text.split(['(', '\n', '·']).next()?;
    let mut date: Option<(u32, u32)> = None;
    let mut month: Option<u32> = None;
    let mut time: Option<NaiveTime> = None;
    for word in text.split([' ', ',']).filter(|w| !w.is_empty()) {
        if let Some(m) = MONTHS.iter().position(|m| word.starts_with(m)) {
            month = Some(m as u32 + 1);
        } else if let (Some(m), None, Ok(d)) = (month, date, word.parse::<u32>()) {
            date = Some((m, d));
        } else if time.is_none() {
            time = clock(word);
        }
    }
    let time = time?;
    let today = now.date_naive();
    let on = |d: NaiveDate| {
        now.timezone()
            .from_local_datetime(&d.and_time(time))
            .earliest()
    };
    let at = match date {
        Some((m, d)) => {
            let this = NaiveDate::from_ymd_opt(today.year(), m, d).and_then(on);
            match this {
                Some(t) if t > now.clone() - Duration::days(1) => t,
                _ => NaiveDate::from_ymd_opt(today.year() + 1, m, d).and_then(on)?,
            }
        }
        None => {
            let t = on(today)?;
            if t > now.clone() - Duration::minutes(JUST_NOW_MIN) {
                t
            } else {
                on(today.succ_opt()?)?
            }
        }
    };
    Some(at.timestamp_millis())
}

fn clock(word: &str) -> Option<NaiveTime> {
    let (digits, half) = match (word.strip_suffix("am"), word.strip_suffix("pm")) {
        (Some(d), _) => (d, Some(0)),
        (_, Some(d)) => (d, Some(12)),
        _ => (word, None),
    };
    let (h, m) = match digits.split_once(':') {
        Some((h, m)) => (h.parse().ok()?, m.parse().ok()?),
        // A bare number is only a time with am or pm behind it.
        None => (half.and(digits.parse::<u32>().ok())?, 0),
    };
    let h = match half {
        Some(add) => h % 12 + add,
        None => h,
    };
    NaiveTime::from_hms_opt(h, m, 0).filter(|t| t.hour() < 24)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_names_its_window_and_its_time() {
        let tz = chrono::FixedOffset::east_opt(3_600).unwrap();
        let at = |m, d, h, min| tz.with_ymd_and_hms(2030, m, d, h, min, 0).unwrap();
        let now = at(12, 25, 3, 0);
        let (five, week) = (Window::FiveHour, Window::Week);
        let table = [
            ("You've hit your session limit · resets 4:40am (Europe/Paris)", five, None, Some(at(12, 25, 4, 40))),
            ("You've hit your 5-hour limit · resets 1am", five, None, Some(at(12, 26, 1, 0))),
            // Said a few minutes after the hour it names: over already, not a day away.
            ("You've hit your session limit · resets 2:50am", five, None, Some(at(12, 25, 2, 50))),
            ("You've hit your weekly limit · resets 12pm (Europe/Paris)", week, None, Some(at(12, 25, 12, 0))),
            ("You've hit your weekly limit · resets Dec 29, 12am (Europe/Paris)", week, None, Some(at(12, 29, 0, 0))),
            ("You've hit your Opus weekly limit · resets Dec 29 at 7:30pm", week, Some("opus"), Some(at(12, 29, 19, 30))),
            (
                "You've hit your monthly spend limit · raise it at example.com/usage?from=cc · your session limit resets 7:40pm (Europe/Paris)",
                five, None, Some(at(12, 25, 19, 40)),
            ),
            ("Claude usage limit reached", five, None, None),
            ("You've hit your session limit · resets soon", five, None, None),
        ];
        for (text, window, model, until) in table {
            let got = read(text, &now);
            assert_eq!(
                (got.window, got.model.as_deref(), got.until),
                (
                    window,
                    model,
                    until.map(|t: DateTime<_>| t.timestamp_millis())
                ),
                "{text}"
            );
        }
        // A date past the turn of the year is next year's.
        let jan = tz.with_ymd_and_hms(2031, 1, 2, 9, 0, 0).unwrap();
        assert_eq!(
            read("weekly limit · resets Jan 2, 9am", &now).until,
            Some(jan.timestamp_millis())
        );
    }
}
