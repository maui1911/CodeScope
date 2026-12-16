//! Five-field cron in an IANA time zone, as a watch's `schedule` names it (`docs/bots/README.md`
//! §5.2): minute, hour, day of month, month, day of week. Each field is `*`, a number, a range
//! `a-b`, any of those with a step `/n`, or a list of them; the day of week runs 0 to 7, with 0
//! and 7 Sunday. When both day fields are restricted, a day matches either, as in classic cron.
//! A local time that a clock change skips runs at the first moment after the gap; one it repeats
//! runs once, the first time.

use anyhow::{Context, Result, bail};
use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;

use crate::time::Millis;

/// How many days ahead the next run is looked for: past it, a schedule never runs (`30 2 31 2 *`).
const LOOK_AHEAD_DAYS: usize = 8 * 366;

/// A parsed cron expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cron {
    minutes: u64,
    hours: u32,
    days: u32,
    months: u16,
    weekdays: u8,
    any_day: bool,
    any_weekday: bool,
}

/// A schedule: when, and in which zone.
#[derive(Debug, Clone)]
pub struct When {
    cron: Cron,
    zone: TimeZone,
}

fn field(text: &str, low: u32, high: u32, name: &str) -> Result<u64> {
    let mut bits = 0u64;
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => {
                let step: u32 = step.parse().ok().filter(|s| *s > 0).with_context(|| {
                    format!("the {name} field's step {step:?} is not a whole number above 0")
                })?;
                (range, step)
            }
            None => (part, 1),
        };
        let number = |text: &str| -> Result<u32> {
            let value: u32 = text
                .parse()
                .ok()
                .filter(|_| text.bytes().all(|b| b.is_ascii_digit()))
                .with_context(|| format!("{text:?} in the {name} field is not a number"))?;
            if !(low..=high).contains(&value) {
                bail!("{value} in the {name} field is outside {low} to {high}");
            }
            Ok(value)
        };
        let (from, to) = match range {
            "*" => (low, high),
            _ => match range.split_once('-') {
                Some((from, to)) => (number(from)?, number(to)?),
                None if step > 1 => (number(range)?, high),
                None => {
                    let value = number(range)?;
                    (value, value)
                }
            },
        };
        if from > to {
            bail!("the range {from}-{to} in the {name} field runs backwards");
        }
        let mut value = Some(from);
        while let Some(at) = value.filter(|at| *at <= to) {
            bits |= 1 << at;
            value = at.checked_add(step);
        }
    }
    Ok(bits)
}

impl Cron {
    /// Reads five fields; refuses anything else.
    pub fn parse(text: &str) -> Result<Cron> {
        let fields: Vec<&str> = text.split_whitespace().collect();
        let [minute, hour, day, month, weekday] = fields[..] else {
            bail!("cron {text:?} needs five fields: minute hour day month weekday");
        };
        let weekdays = field(weekday, 0, 7, "day-of-week")?;
        Ok(Cron {
            minutes: field(minute, 0, 59, "minute")?,
            hours: field(hour, 0, 23, "hour")? as u32,
            days: field(day, 1, 31, "day-of-month")? as u32,
            months: field(month, 1, 12, "month")? as u16,
            weekdays: ((weekdays | (weekdays >> 7)) & 0x7f) as u8,
            any_day: day.starts_with('*'),
            any_weekday: weekday.starts_with('*'),
        })
    }

    fn on(&self, date: Date) -> bool {
        if self.months & (1 << date.month()) == 0 {
            return false;
        }
        let day = self.days & (1 << date.day()) != 0;
        let weekday = self.weekdays & (1 << date.weekday().to_sunday_zero_offset()) != 0;
        match (self.any_day, self.any_weekday) {
            (false, false) => day || weekday,
            _ => day && weekday,
        }
    }
}

impl When {
    /// A cron in the time zone `zone`.
    pub fn parse(cron: &str, zone: &str) -> Result<When> {
        let zone = TimeZone::get(zone).with_context(|| {
            format!("{zone:?} is not an IANA time zone such as Europe/Amsterdam")
        })?;
        Ok(When { cron: Cron::parse(cron)?, zone })
    }

    /// The most runs it has on one day.
    pub fn most_a_day(&self) -> usize {
        (self.cron.minutes.count_ones() * self.cron.hours.count_ones()) as usize
    }

    /// The first run after `after`, if there is one within eight years.
    pub fn next_after(&self, after: Millis) -> Option<Millis> {
        let start = jiff::Timestamp::from_millisecond(after).ok()?.to_zoned(self.zone.clone());
        let mut date = start.date();
        // A run in a gap lands after it, so a candidate from the hour before `start` may still
        // be later; start a day early and let the comparison decide.
        date = date.yesterday().ok()?;
        for _ in 0..LOOK_AHEAD_DAYS {
            // A time a clock change skips lands after the gap, so it can come after a later
            // local time of the same day, or of the next: the earliest of both days wins.
            if let Some(first) = self.first_on(date, after) {
                let next = date.tomorrow().ok().and_then(|next| self.first_on(next, after));
                return Some(next.map_or(first, |next| next.min(first)));
            }
            date = date.tomorrow().ok()?;
        }
        None
    }

    /// The earliest run on the local `date` after `after`.
    fn first_on(&self, date: Date, after: Millis) -> Option<Millis> {
        if !self.cron.on(date) {
            return None;
        }
        let hours = (0..24).filter(|h| self.cron.hours & (1 << h) != 0);
        hours
            .flat_map(|hour| {
                let minutes = (0..60).filter(|m| self.cron.minutes & (1u64 << m) != 0);
                minutes.filter_map(move |minute| self.at(date.at(hour as i8, minute as i8, 0, 0)))
            })
            .filter(|at| *at > after)
            .min()
    }

    /// The last run at or before `at`, no earlier than `since`.
    pub fn last_by(&self, since: Millis, at: Millis) -> Option<Millis> {
        let mut last = None;
        let mut from = since - 1;
        while let Some(next) = self.next_after(from).filter(|next| *next <= at) {
            last = Some(next);
            from = next;
        }
        last
    }

    fn at(&self, local: DateTime) -> Option<Millis> {
        let zoned = self.zone.to_ambiguous_zoned(local).compatible().ok()?;
        Some(zoned.timestamp().as_millisecond())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::{DAY, HOUR, MINUTE, parse_rfc3339, rfc3339};

    fn next(cron: &str, zone: &str, after: &str) -> String {
        let when = When::parse(cron, zone).unwrap();
        rfc3339(when.next_after(parse_rfc3339(after).unwrap()).unwrap())
    }

    #[test]
    fn a_schedule_runs_at_the_next_local_time_that_matches() {
        assert_eq!(
            next("30 2 * * *", "Europe/Amsterdam", "2026-12-13T12:00:00Z"),
            "2026-12-14T01:30:00Z",
        );
        assert_eq!(
            next("30 2 * * *", "Europe/Amsterdam", "2026-07-13T12:00:00Z"),
            "2026-07-14T00:30:00Z",
        );
        assert_eq!(
            next("0 7 * * 1-5", "UTC", "2026-12-11T07:00:00Z"),
            "2026-12-14T07:00:00Z",
            "Friday's done, Monday next"
        );
        assert_eq!(next("0 8 * * 1", "UTC", "2026-12-13T09:00:00Z"), "2026-12-14T08:00:00Z");
        assert_eq!(
            next("0 8 * * 7", "UTC", "2026-12-12T09:00:00Z"),
            "2026-12-13T08:00:00Z",
            "7 is Sunday"
        );
        assert_eq!(next("*/15 * * * *", "UTC", "2026-12-13T12:07:30Z"), "2026-12-13T12:15:00Z");
        assert_eq!(next("5,35 */6 * * *", "UTC", "2026-12-13T12:40:00Z"), "2026-12-13T18:05:00Z");
        assert_eq!(next("0 0 29 2 *", "UTC", "2026-03-01T00:00:00Z"), "2028-02-29T00:00:00Z");
        assert_eq!(
            next("0 12 1 * 1", "UTC", "2026-12-01T13:00:00Z"),
            "2026-12-07T12:00:00Z",
            "day or weekday"
        );
    }

    #[test]
    fn a_clock_change_runs_a_skipped_time_after_the_gap_and_a_repeated_one_once() {
        // 2026-03-29: Amsterdam skips 02:00-03:00; 2026-10-25: it repeats 02:00-03:00.
        assert_eq!(
            next("30 2 * * *", "Europe/Amsterdam", "2026-03-28T12:00:00Z"),
            "2026-03-29T01:30:00Z",
        );
        let when = When::parse("30 2 * * *", "Europe/Amsterdam").unwrap();
        let first = parse_rfc3339("2026-10-25T00:30:00Z").unwrap();
        assert_eq!(when.next_after(first - 1), Some(first));
        assert_eq!(rfc3339(when.next_after(first).unwrap()), "2026-10-26T01:30:00Z");
    }

    #[test]
    fn a_half_hour_clock_change_keeps_the_runs_in_time_order() {
        // 2026-10-04: Lord Howe skips 02:00-02:30, so 02:15 runs at 02:45 (+11), after 02:40.
        let when = When::parse("15,40 2 * * *", "Australia/Lord_Howe").unwrap();
        let before = parse_rfc3339("2026-10-03T12:00:00Z").unwrap();
        let first = when.next_after(before).unwrap();
        assert_eq!(rfc3339(first), "2026-10-03T15:40:00Z", "02:40 +11 comes first");
        let second = when.next_after(first).unwrap();
        assert_eq!(rfc3339(second), "2026-10-03T15:45:00Z", "then the skipped 02:15");
    }

    #[test]
    fn a_step_past_the_field_sets_its_start_alone() {
        let when = When::parse("1/4294967295 * * * *", "UTC").unwrap();
        let noon = parse_rfc3339("2026-12-13T12:00:00Z").unwrap();
        assert_eq!(rfc3339(when.next_after(noon).unwrap()), "2026-12-13T12:01:00Z");
    }

    #[test]
    fn the_last_run_by_a_moment_is_the_latest_one_only() {
        let when = When::parse("0 * * * *", "UTC").unwrap();
        let noon = parse_rfc3339("2026-12-13T12:00:00Z").unwrap();
        assert_eq!(when.last_by(noon - 5 * HOUR, noon + 30 * MINUTE), Some(noon));
        assert_eq!(when.last_by(noon + MINUTE, noon + 30 * MINUTE), None);
        assert_eq!(when.last_by(noon, noon), Some(noon), "a run at the moment itself counts");
        let never = When::parse("0 0 31 2 *", "UTC").unwrap();
        assert_eq!(never.next_after(noon), None);
        assert_eq!(never.last_by(noon - DAY, noon), None);
    }

    #[test]
    fn a_cron_or_a_zone_the_host_cannot_read_is_refused() {
        for (cron, zone, says) in [
            ("30 2 * *", "UTC", "five fields"),
            ("60 2 * * *", "UTC", "outside 0 to 59"),
            ("30 2 * * 8", "UTC", "outside 0 to 7"),
            ("30 2 0 * *", "UTC", "outside 1 to 31"),
            ("30 5-2 * * *", "UTC", "runs backwards"),
            ("*/0 * * * *", "UTC", "step"),
            ("a * * * *", "UTC", "not a number"),
            ("+1 * * * *", "UTC", "not a number"),
            ("30 2 * * MON", "UTC", "not a number"),
            ("30 2 * * *", "Europe/Amsterdm", "IANA time zone"),
        ] {
            let error = format!("{:#}", When::parse(cron, zone).unwrap_err());
            assert!(error.contains(says), "{cron} {zone}: {error}");
        }
    }
}
