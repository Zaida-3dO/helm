//! The quiet hours of a person's phone: from one local time to another, nothing that nobody asked
//! for reaches it.
//!
//! What still goes: a row their Telegram chat marks urgent, a row that carries a request (their
//! own words, or a schedule of theirs that has just run), what the hub sends itself, and the
//! digest at the hour they chose. A question or an approval waits as well, unless they are on
//! Telegram at the time ([`present`]). Edits and the pinned list make no sound and are not held.
//!
//! Nothing is lost. A held row keeps the reason [`HELD`], and when the quiet hours end all of them
//! go to the Telegram chat as one batch to be told in one message ([`crate::tg_gate`]).
//!
//! The quiet hours are part of the filter: with it off there is no queue to keep anything in.

use crate::telegram::{self, PolicyFile};
use crate::tg_ledger::{Kind, Row, FALLBACK_MESSAGE_MS};
use chrono::{Duration, Local, NaiveDateTime, NaiveTime, TimeZone};

/// The reason on a row held only by the quiet hours.
pub(crate) const HELD: &str = "quiet hours";
/// Someone who wrote on Telegram this lately is there, and can be asked something.
const PRESENT_MS: i64 = 30 * 60_000;

/// The end of the quiet hours `at` falls in; `None` outside them. From and until the same time
/// means none at all.
fn end_of(at: NaiveDateTime, from: NaiveTime, until: NaiveTime) -> Option<NaiveDateTime> {
    let t = at.time();
    let (inside, tomorrow) = if from < until {
        (t >= from && t < until, false)
    } else {
        (from != until && (t >= from || t < until), t >= from)
    };
    inside.then(|| (at.date() + Duration::days(i64::from(tomorrow))).and_time(until))
}

fn times(p: &PolicyFile) -> Option<(NaiveTime, NaiveTime)> {
    if !p.gate || !p.quiet {
        return None;
    }
    let read = |s: &str| {
        let (h, m) = telegram::hhmm(s)?;
        NaiveTime::from_hms_opt(h, m, 0)
    };
    Some((read(&p.quiet_from)?, read(&p.quiet_until)?))
}

fn local(ms: i64) -> Option<NaiveDateTime> {
    Some(Local.timestamp_millis_opt(ms).single()?.naive_local())
}

/// When the quiet hours holding at `now` end; `None` when they do not hold.
pub(crate) fn until(p: &PolicyFile, now: i64) -> Option<i64> {
    let (from, until) = times(p)?;
    let end = end_of(local(now)?, from, until)?;
    // An hour the clocks skip has no such moment: the next one there is.
    (0..=2)
        .find_map(|h| {
            Local
                .from_local_datetime(&(end + Duration::hours(h)))
                .earliest()
        })
        .map(|t| t.timestamp_millis())
}

/// From when a row made at `created` has been able to go: then, or the end of the quiet hours it
/// was made in or that began before its wait was over.
pub(crate) fn waiting_since(p: &PolicyFile, created: i64) -> i64 {
    until(p, created)
        .or_else(|| until(p, created + FALLBACK_MESSAGE_MS))
        .unwrap_or(created)
}

/// How far into the quiet hours a schedule may fire and still be meant for the person.
const EVENING_MS: i64 = 60 * 60_000;

/// Whether a schedule that fired at `at` was timed for the person to hear from then: by day, or as
/// the quiet hours begin (an evening check-in). One in the small hours was timed to be out of
/// their way.
pub(crate) fn meant_for_them(p: &PolicyFile, at: i64) -> bool {
    until(p, at).is_none() || until(p, at - EVENING_MS).is_none()
}

/// Whether the person is on Telegram now, going by when they last wrote there.
pub(crate) fn present(seen: Option<i64>, now: i64) -> bool {
    seen.is_some_and(|at| now - at <= PRESENT_MS)
}

/// Whether the quiet hours keep this row back, given whether the person is there. Every approval
/// carries a request of Helm's own, which is not the person asking to be asked at night.
pub(crate) fn holds(row: &Row, present: bool) -> bool {
    match row.kind {
        Kind::Ask => row.asked.is_none() && !present,
        Kind::Approval => !present,
        _ => !row.wanted(),
    }
}

/// What a batch says about them.
pub(crate) fn line(until: i64) -> String {
    let at = crate::tg_sent::clock_at(until);
    format!(
        "It is quiet until {at}: what nobody asked for waits, and at {at} it all comes back to you \
         to tell in one message. Hold it. Send now, with urgent, only what would do harm by \
         waiting until {at}."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_quiet_hours_run_over_midnight_and_end_on_the_right_day() {
        let at = |s: &str| {
            NaiveDateTime::parse_from_str(s, "%d %H:%M")
                .ok()
                .or_else(|| {
                    NaiveDateTime::parse_from_str(&format!("2026-05-{s}"), "%Y-%m-%d %H:%M").ok()
                })
        };
        let t = |s: &str| NaiveTime::parse_from_str(s, "%H:%M").unwrap();
        // (now, from, until, when they end)
        for (now, from, until, want) in [
            ("04 22:59", "23:00", "10:30", None),
            ("04 23:00", "23:00", "10:30", Some("05 10:30")),
            ("05 00:34", "23:00", "10:30", Some("05 10:30")),
            ("05 10:29", "23:00", "10:30", Some("05 10:30")),
            ("05 10:30", "23:00", "10:30", None),
            ("05 13:00", "12:00", "14:00", Some("05 14:00")),
            ("05 14:00", "12:00", "14:00", None),
            ("05 03:00", "00:00", "00:00", None),
        ] {
            assert_eq!(
                end_of(at(now).unwrap(), t(from), t(until)),
                want.and_then(at),
                "{now} in {from}-{until}"
            );
        }
        // A schedule speaks by day and as the quiet hours begin, never in the small hours.
        let p = PolicyFile::default();
        let ms = |s: &str| {
            let t = at(s).unwrap();
            Local.from_local_datetime(&t).unwrap().timestamp_millis()
        };
        for (fired, want) in [
            ("04 11:00", true),
            ("04 23:00", true),
            ("05 01:00", false),
            ("05 10:00", false),
            ("05 10:30", true),
        ] {
            assert_eq!(meant_for_them(&p, ms(fired)), want, "{fired}");
        }
        // On unless turned off, 23:00 to 10:30; off with the switch, and with the filter.
        assert_eq!(
            (p.quiet, p.quiet_from.as_str(), p.quiet_until.as_str()),
            (true, "23:00", "10:30")
        );
        assert!(times(&p).is_some());
        for off in [
            PolicyFile {
                quiet: false,
                ..p.clone()
            },
            PolicyFile { gate: false, ..p },
        ] {
            assert!(times(&off).is_none());
        }
    }
}
