//! When a schedule next fires.
//!
//! Four kinds: once, every N seconds, and weekly or monthly at a local time on chosen days. The
//! maths is
//! pure: it takes the clock reading and a [`Zone`] that answers "what is the UTC offset at this
//! instant", so tests drive daylight-saving changes without touching the machine's timezone.
//!
//! **Coalescing.** The next run is always the first slot after *now*, so any number of missed
//! slots (the app was quit, the machine slept, the chat was busy) collapse into the one run that
//! claims them.

use crate::types::Timing;

pub const MIN_INTERVAL_SECS: u64 = 60;
pub const MAX_INTERVAL_SECS: u64 = 31_536_000;

const DAY_MS: i64 = 86_400_000;
const DAY_SECS: u64 = 86_400;
/// Days from 0001-01-01 (the first day in chrono's count) to 1970-01-01.
const EPOCH_FROM_CE: i32 = 719_163;

/// The UTC offset in force at an instant.
pub trait Zone: Send + Sync {
    /// Seconds east of UTC at `utc_ms`.
    fn offset_secs(&self, utc_ms: i64) -> i32;
}

/// The machine's local timezone.
pub struct LocalZone;

impl Zone for LocalZone {
    fn offset_secs(&self, utc_ms: i64) -> i32 {
        use chrono::{Local, Offset, TimeZone};
        match chrono::DateTime::from_timestamp_millis(utc_ms) {
            Some(utc) => Local
                .offset_from_utc_datetime(&utc.naive_utc())
                .fix()
                .local_minus_utc(),
            None => 0,
        }
    }
}

/// A constant offset (tests and fallbacks).
pub struct FixedZone(pub i32);

impl Zone for FixedZone {
    fn offset_secs(&self, _utc_ms: i64) -> i32 {
        self.0
    }
}

/// The validation message for a timing that can never run, or `None` when it is well formed.
pub fn check(t: &Timing) -> Option<String> {
    match t {
        Timing::Once { at } => {
            (*at < 0 || *at > 253_402_300_799_000).then(|| "Pick a valid date and time.".into())
        }
        Timing::Interval { seconds, .. } => (!(MIN_INTERVAL_SECS..=MAX_INTERVAL_SECS)
            .contains(seconds))
        .then(|| "Repeat between every 1 minute and every 365 days.".into()),
        Timing::Weekly { hour, minute, days } => {
            if *hour > 23 || *minute > 59 {
                return Some("Pick a time of day between 00:00 and 23:59.".into());
            }
            if days.is_empty() || days.len() > 7 || days.iter().any(|d| *d > 6) {
                return Some("Pick at least one weekday.".into());
            }
            let mut seen = [false; 7];
            for d in days {
                if std::mem::replace(&mut seen[*d as usize], true) {
                    return Some("Each weekday can be picked once.".into());
                }
            }
            None
        }
        Timing::Monthly { hour, minute, days } => {
            if *hour > 23 || *minute > 59 {
                return Some("Pick a time of day between 00:00 and 23:59.".into());
            }
            if days.is_empty() || days.len() > 31 || days.iter().any(|d| !(1..=31).contains(d)) {
                return Some("Pick days of the month between 1 and 31.".into());
            }
            let mut seen = [false; 32];
            for d in days {
                if std::mem::replace(&mut seen[*d as usize], true) {
                    return Some("Each day can be picked once.".into());
                }
            }
            None
        }
    }
}

/// The first run of a new or re-timed schedule, which must lie after `now`. `None` when it
/// would not (a one-time date in the past, a start time already gone).
pub fn first_run(t: &Timing, now: i64, zone: &dyn Zone) -> Option<i64> {
    match t {
        Timing::Once { at } => (*at > now).then_some(*at),
        Timing::Interval { seconds, start_at } => {
            let at = start_at.unwrap_or_else(|| now + (*seconds as i64) * 1000);
            (at > now).then_some(at)
        }
        Timing::Weekly { hour, minute, days } => next_weekly(zone, now, *hour, *minute, days),
        Timing::Monthly { hour, minute, days } => next_monthly(zone, now, *hour, *minute, days),
    }
}

/// The next run of a schedule that is already running, found again after the clock or the
/// timezone changed. Unlike [`first_run`] it keeps a whole-day repeat whose start has passed.
pub fn replan(t: &Timing, now: i64, zone: &dyn Zone) -> Option<i64> {
    match whole_days(t) {
        Some((start, step)) if start <= now => next_day_step(zone, start, step, now),
        _ => first_run(t, now, zone),
    }
}

/// The run after an occurrence that was due at `due` and is being claimed at `now`. `None` for a
/// one-time schedule, which completes. Skipped slots are not replayed.
pub fn next_after(t: &Timing, due: i64, now: i64, zone: &dyn Zone) -> Option<i64> {
    match t {
        Timing::Once { .. } => None,
        Timing::Interval { seconds, .. } => match whole_days(t) {
            Some((start, step)) => next_day_step(zone, start, step, now.max(due)),
            None => {
                let period = (*seconds as i64) * 1000;
                let behind = (now - due).max(0);
                Some(due + (behind / period + 1) * period)
            }
        },
        Timing::Weekly { hour, minute, days } => next_weekly(zone, now, *hour, *minute, days),
        Timing::Monthly { hour, minute, days } => next_monthly(zone, now, *hour, *minute, days),
    }
}

/// Whether a timing follows the clock, so a daylight-saving change or a new timezone moves its
/// next run: weekly, monthly, and a repeat of whole days that has a start time.
pub fn follows_clock(t: &Timing) -> bool {
    matches!(t, Timing::Weekly { .. } | Timing::Monthly { .. }) || whole_days(t).is_some()
}

/// The start and the step in days of a repeat of whole days with a start time. Such a repeat keeps
/// the local time of its start across clock changes; any other repeat counts plain seconds.
fn whole_days(t: &Timing) -> Option<(i64, i64)> {
    match t {
        Timing::Interval {
            seconds,
            start_at: Some(start),
        } if *seconds >= DAY_SECS && *seconds % DAY_SECS == 0 => {
            Some((*start, (*seconds / DAY_SECS) as i64))
        }
        _ => None,
    }
}

/// The first run strictly after `after` on the days that are `start`'s local date plus a multiple
/// of `step`, at the local time of `start`. A local time that does not exist that day runs at the
/// same wall time plus the length of the gap; one that happens twice uses the earlier instant.
fn next_day_step(zone: &dyn Zone, start: i64, step: i64, after: i64) -> Option<i64> {
    let local = |u: i64| u + zone.offset_secs(u) as i64 * 1000;
    let start_date = local(start).div_euclid(DAY_MS);
    let time_of_day = local(start).rem_euclid(DAY_MS);
    let after_date = local(after).div_euclid(DAY_MS);
    let first = ((after_date - start_date) / step).max(0).saturating_sub(1);
    (first..first + 4).find_map(|k| {
        let wall = (start_date + k * step) * DAY_MS + time_of_day;
        wall_to_utc_or_gap(zone, wall).filter(|u| *u > after)
    })
}

/// The next local `hour:minute` on one of `days` (Monday = 0) strictly after `after`. A time that
/// does not exist (spring forward) is skipped; one that happens twice (fall back) uses the
/// earlier instant.
pub fn next_weekly(zone: &dyn Zone, after: i64, hour: u8, minute: u8, days: &[u8]) -> Option<i64> {
    if days.is_empty() {
        return None;
    }
    let local_now = after + zone.offset_secs(after) as i64 * 1000;
    let today = local_now.div_euclid(DAY_MS);
    for k in 0..=14 {
        let date = today + k;
        // 1970-01-01 was a Thursday, which is 3 with Monday = 0.
        let weekday = (date + 3).rem_euclid(7) as u8;
        if !days.contains(&weekday) {
            continue;
        }
        let wall = date * DAY_MS + (hour as i64 * 60 + minute as i64) * 60_000;
        if let Some(u) = wall_to_utc(zone, wall) {
            if u > after {
                return Some(u);
            }
        }
    }
    None
}

/// The next local `hour:minute` on one of the month's `days` (1 to 31) strictly after `after`. A
/// day past the end of a short month is that month's last day, and days that collapse onto the
/// same last day run once. A time that does not exist (spring forward) runs at the same wall time
/// plus the gap, so a monthly run is not lost; one that happens twice uses the earlier instant.
pub fn next_monthly(zone: &dyn Zone, after: i64, hour: u8, minute: u8, days: &[u8]) -> Option<i64> {
    use chrono::{Datelike, NaiveDate};
    if days.is_empty() {
        return None;
    }
    let local_now = after + zone.offset_secs(after) as i64 * 1000;
    let today =
        NaiveDate::from_num_days_from_ce_opt(local_now.div_euclid(DAY_MS) as i32 + EPOCH_FROM_CE)?;
    let time_of_day = (hour as i64 * 60 + minute as i64) * 60_000;
    let (mut year, mut month) = (today.year(), today.month());
    for _ in 0..15 {
        let last = last_day_of_month(year, month)?;
        let mut wanted: Vec<u32> = days.iter().map(|d| (*d as u32).min(last)).collect();
        wanted.sort_unstable();
        wanted.dedup();
        for day in wanted {
            let date = NaiveDate::from_ymd_opt(year, month, day)?;
            let wall = (date.num_days_from_ce() - EPOCH_FROM_CE) as i64 * DAY_MS + time_of_day;
            if let Some(u) = wall_to_utc_or_gap(zone, wall).filter(|u| *u > after) {
                return Some(u);
            }
        }
        (year, month) = if month == 12 {
            (year + 1, 1)
        } else {
            (year, month + 1)
        };
    }
    None
}

fn last_day_of_month(year: i32, month: u32) -> Option<u32> {
    use chrono::{Datelike, NaiveDate};
    let (y, m) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    NaiveDate::from_ymd_opt(y, m, 1)?
        .pred_opt()
        .map(|d| d.day())
}

/// Like [`wall_to_utc`], but a wall time that does not exist (the clock jumped over it) is read
/// with the offset from before the jump, which lands the same wall time plus the length of the
/// gap.
fn wall_to_utc_or_gap(zone: &dyn Zone, wall: i64) -> Option<i64> {
    wall_to_utc(zone, wall).or_else(|| Some(wall - zone.offset_secs(wall - DAY_MS) as i64 * 1000))
}

/// The UTC instant whose local wall time is `wall` (both in ms); the earlier one when there are
/// two, `None` when there is none.
fn wall_to_utc(zone: &dyn Zone, wall: i64) -> Option<i64> {
    let before = zone.offset_secs(wall - DAY_MS) as i64 * 1000;
    let after = zone.offset_secs(wall + DAY_MS) as i64 * 1000;
    [wall - before, wall - after]
        .into_iter()
        .filter(|u| u + zone.offset_secs(*u) as i64 * 1000 == wall)
        .min()
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: i64 = 3_600_000;

    /// A zone that moves from one offset to another at an instant (a DST change).
    struct Switch {
        at: i64,
        before: i32,
        after: i32,
    }
    impl Zone for Switch {
        fn offset_secs(&self, utc_ms: i64) -> i32 {
            if utc_ms < self.at {
                self.before
            } else {
                self.after
            }
        }
    }

    // A Monday 00:00 UTC (2026-10-19).
    const MON: i64 = 20_745 * DAY_MS;

    #[test]
    fn the_test_anchor_is_a_monday() {
        assert_eq!((MON.div_euclid(DAY_MS) + 3).rem_euclid(7), 0);
    }

    #[test]
    fn interval_missed_slots_collapse_into_one_next_slot_on_the_grid() {
        let t = Timing::Interval {
            seconds: 1800,
            start_at: None,
        };
        let due = MON + 10 * HOUR;
        // Five slots missed (2h 40m late): the next is the first grid slot after now.
        let now = due + 2 * HOUR + 40 * 60_000;
        assert_eq!(
            next_after(&t, due, now, &FixedZone(0)),
            Some(due + 3 * HOUR)
        );
        // Claimed on time: just one period on.
        assert_eq!(
            next_after(&t, due, due + 5, &FixedZone(0)),
            Some(due + 1_800_000)
        );
        // Claimed exactly on a later slot: strictly after now.
        assert_eq!(
            next_after(&t, due, due + 1_800_000, &FixedZone(0)),
            Some(due + 3_600_000)
        );
    }

    #[test]
    fn once_completes_and_must_be_in_the_future() {
        let t = Timing::Once { at: MON + HOUR };
        assert_eq!(first_run(&t, MON, &FixedZone(0)), Some(MON + HOUR));
        assert_eq!(first_run(&t, MON + 2 * HOUR, &FixedZone(0)), None);
        assert_eq!(next_after(&t, MON + HOUR, MON + HOUR, &FixedZone(0)), None);
    }

    #[test]
    fn interval_first_run_is_start_or_one_period_out() {
        let z = FixedZone(0);
        let t = Timing::Interval {
            seconds: 60,
            start_at: None,
        };
        assert_eq!(first_run(&t, MON, &z), Some(MON + 60_000));
        let s = Timing::Interval {
            seconds: 60,
            start_at: Some(MON + HOUR),
        };
        assert_eq!(first_run(&s, MON, &z), Some(MON + HOUR));
        let past = Timing::Interval {
            seconds: 60,
            start_at: Some(MON - 1),
        };
        assert_eq!(first_run(&past, MON, &z), None);
    }

    #[test]
    fn weekly_picks_the_next_matching_local_time() {
        // Monday 12:00 in +2 is 10:00 UTC. From 09:00 UTC (11:00 local) it is today; from the
        // run itself it is Wednesday.
        let z = FixedZone(2 * 3600);
        let days = [0u8, 2];
        let today_noon = MON + 10 * HOUR;
        assert_eq!(
            next_weekly(&z, MON + 9 * HOUR, 12, 0, &days),
            Some(today_noon)
        );
        assert_eq!(
            next_weekly(&z, today_noon, 12, 0, &days),
            Some(today_noon + 2 * DAY_MS)
        );
    }

    #[test]
    fn weekly_uses_local_days_not_utc_days() {
        // 23:30 UTC on Sunday is already Monday 01:30 in +2, so "Monday 01:00" is next week.
        let z = FixedZone(2 * 3600);
        let sun_2330 = MON - HOUR / 2;
        let next = next_weekly(&z, sun_2330, 1, 0, &[0]).unwrap();
        // Next Monday 01:00 local = Sunday 23:00 UTC a week on.
        assert_eq!(next, MON + 7 * DAY_MS - HOUR);
    }

    #[test]
    fn a_spring_forward_time_that_does_not_exist_is_skipped() {
        // The offset goes 0 to +1h at Mon 01:00 UTC, so local 01:30 on Monday never happens
        // (local time jumps from 01:00 to 02:00). Tuesday 01:30 local is Tuesday 00:30 UTC (offset +1).
        let z = Switch {
            at: MON + HOUR,
            before: 0,
            after: 3600,
        };
        let next = next_weekly(&z, MON - HOUR, 1, 30, &[0, 1]).unwrap();
        assert_eq!(next, MON + DAY_MS + 30 * 60_000);
    }

    #[test]
    fn a_fall_back_time_that_happens_twice_uses_the_earlier_instant() {
        // The offset goes +1h to +0 at Mon 01:00 UTC: local 01:30 happens at 00:30 UTC (offset
        // +1) and again at 01:30 UTC (offset +0). The earlier one wins.
        let z = Switch {
            at: MON + HOUR,
            before: 3600,
            after: 0,
        };
        let next = next_weekly(&z, MON - HOUR, 1, 30, &[0]).unwrap();
        assert_eq!(next, MON + 30 * 60_000);
    }

    /// A UTC instant from a calendar date and time.
    fn utc(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> i64 {
        chrono::NaiveDate::from_ymd_opt(y, mo, d)
            .unwrap()
            .and_hms_opt(h, mi, 0)
            .unwrap()
            .and_utc()
            .timestamp_millis()
    }

    #[test]
    fn monthly_runs_on_the_listed_days_and_clamps_to_short_months() {
        let z = FixedZone(0);
        let all = [29u8, 30, 31];
        // (from, days, the run that follows). Each row is "the first 10:00 on a listed day after".
        let rows: [(i64, &[u8], i64); 12] = [
            // The 1st and the 15th, over a month and a year end.
            (utc(2026, 10, 10, 12, 0), &[1, 15], utc(2026, 10, 15, 10, 0)),
            (utc(2026, 10, 15, 10, 0), &[1, 15], utc(2026, 11, 1, 10, 0)),
            (utc(2026, 12, 15, 10, 0), &[1, 15], utc(2027, 1, 1, 10, 0)),
            // Before the time on a listed day is still that day.
            (utc(2026, 10, 15, 9, 59), &[15], utc(2026, 10, 15, 10, 0)),
            // The 31st: the 30-day month, a short February, a leap February.
            (utc(2026, 3, 31, 10, 0), &[31], utc(2026, 4, 30, 10, 0)),
            (utc(2027, 1, 31, 10, 0), &[31], utc(2027, 2, 28, 10, 0)),
            (utc(2028, 1, 31, 10, 0), &[31], utc(2028, 2, 29, 10, 0)),
            (utc(2027, 2, 28, 10, 0), &[31], utc(2027, 3, 31, 10, 0)),
            // 29, 30 and 31 collapse onto February's last day once, then each is itself again.
            (utc(2027, 2, 1, 0, 0), &all, utc(2027, 2, 28, 10, 0)),
            (utc(2027, 2, 28, 10, 0), &all, utc(2027, 3, 29, 10, 0)),
            (utc(2028, 2, 1, 0, 0), &all, utc(2028, 2, 29, 10, 0)),
            // The century year that is not a leap year.
            (utc(2100, 1, 31, 10, 0), &[30], utc(2100, 2, 28, 10, 0)),
        ];
        for (from, days, want) in rows {
            assert_eq!(next_monthly(&z, from, 10, 0, days), Some(want), "{days:?}");
        }
        // Local days, not UTC days: 23:30 UTC on the last of October is already November in +2,
        // so "the 1st at 10:00" is 10:00 on 1 November local, which is 08:00 UTC.
        let east = FixedZone(2 * 3600);
        assert_eq!(
            next_monthly(&east, utc(2026, 10, 31, 23, 30), 10, 0, &[1]),
            Some(utc(2026, 11, 1, 8, 0))
        );
    }

    #[test]
    fn monthly_across_a_spring_forward_and_a_fall_back_hour() {
        // The clock goes from +0 to +1h at 01:00 UTC on the 15th: 01:30 local never happens that
        // day, so the run is not lost, it moves to 02:30 local, which is 01:30 UTC.
        let spring = Switch {
            at: utc(2026, 3, 15, 1, 0),
            before: 0,
            after: 3600,
        };
        assert_eq!(
            next_monthly(&spring, utc(2026, 3, 1, 0, 0), 1, 30, &[15]),
            Some(utc(2026, 3, 15, 1, 30))
        );
        // The clock goes from +1h to +0 at 01:00 UTC: 01:30 local happens twice, at 00:30 UTC and
        // again at 01:30 UTC. The earlier one wins.
        let fall = Switch {
            at: utc(2026, 10, 25, 1, 0),
            before: 3600,
            after: 0,
        };
        assert_eq!(
            next_monthly(&fall, utc(2026, 10, 1, 0, 0), 1, 30, &[25]),
            Some(utc(2026, 10, 25, 0, 30))
        );
    }

    #[test]
    fn a_repeat_of_whole_days_keeps_its_local_time_across_a_clock_change() {
        // Every 4 days at 22:00, started in winter time (+0). The clock goes to +1h on 8 March at
        // 01:00 UTC, so 22:00 local is 21:00 UTC from then on.
        let z = Switch {
            at: utc(2026, 3, 8, 1, 0),
            before: 0,
            after: 3600,
        };
        let start = utc(2026, 3, 1, 22, 0);
        let t = Timing::Interval {
            seconds: 4 * 86_400,
            start_at: Some(start),
        };
        let due = utc(2026, 3, 5, 22, 0);
        // On time, and an hour late: the next run is on the 9th at 22:00 local.
        let ninth = utc(2026, 3, 9, 21, 0);
        assert_eq!(next_after(&t, due, due + 5, &z), Some(ninth));
        assert_eq!(next_after(&t, due, due + HOUR, &z), Some(ninth));
        // Several runs missed: the next is the first 22:00 local on the 4-day grid after now.
        assert_eq!(
            next_after(&t, due, utc(2026, 3, 10, 6, 0), &z),
            Some(utc(2026, 3, 13, 21, 0))
        );
        // Re-planned after a clock change with the start long gone, it stays on the grid.
        assert_eq!(replan(&t, utc(2026, 3, 6, 0, 0), &z), Some(ninth));
        // A start still ahead is the first run itself.
        assert_eq!(replan(&t, utc(2026, 2, 1, 0, 0), &z), Some(start));
        // The same period without a start is a plain grid of 4 x 24 hours.
        let plain = Timing::Interval {
            seconds: 4 * 86_400,
            start_at: None,
        };
        assert_eq!(
            next_after(&plain, due, due + 5, &z),
            Some(due + 4 * 86_400_000)
        );
        // A period that is not whole days with a start is a plain grid too.
        let hours = Timing::Interval {
            seconds: 36 * 3600,
            start_at: Some(start),
        };
        assert_eq!(
            next_after(&hours, start, start + 5, &z),
            Some(start + 36 * HOUR)
        );
        assert!(follows_clock(&t) && !follows_clock(&plain) && !follows_clock(&hours));
    }

    #[test]
    fn check_rejects_what_can_never_run() {
        assert!(check(&Timing::Interval {
            seconds: 59,
            start_at: None
        })
        .is_some());
        assert!(check(&Timing::Interval {
            seconds: 60,
            start_at: None
        })
        .is_none());
        assert!(check(&Timing::Interval {
            seconds: MAX_INTERVAL_SECS + 1,
            start_at: None
        })
        .is_some());
        assert!(check(&Timing::Weekly {
            hour: 24,
            minute: 0,
            days: vec![0]
        })
        .is_some());
        assert!(check(&Timing::Weekly {
            hour: 1,
            minute: 0,
            days: vec![]
        })
        .is_some());
        assert!(check(&Timing::Weekly {
            hour: 1,
            minute: 0,
            days: vec![1, 1]
        })
        .is_some());
        assert!(check(&Timing::Weekly {
            hour: 1,
            minute: 0,
            days: vec![7]
        })
        .is_some());
        assert!(check(&Timing::Weekly {
            hour: 23,
            minute: 59,
            days: vec![0, 6]
        })
        .is_none());
        for (hour, days, bad) in [
            (10, vec![], true),
            (10, vec![0], true),
            (10, vec![32], true),
            (10, vec![1, 1], true),
            (24, vec![1], true),
            (10, (1..=32).collect(), true),
            (10, vec![1], false),
            (23, vec![31, 1, 15], false),
            (0, (1..=31).collect(), false),
        ] {
            let t = Timing::Monthly {
                hour,
                minute: 0,
                days: days.clone(),
            };
            assert_eq!(check(&t).is_some(), bad, "{hour} {days:?}");
        }
    }
}
