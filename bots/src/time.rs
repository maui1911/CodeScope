//! Time as the host stores it: milliseconds since the Unix epoch, UTC.

use std::time::{SystemTime, UNIX_EPOCH};

/// Milliseconds since 1970-01-01T00:00:00Z.
pub type Millis = i64;

/// One second in `Millis`.
pub const SECOND: Millis = 1_000;
/// One minute in `Millis`.
pub const MINUTE: Millis = 60 * SECOND;
/// One hour in `Millis`.
pub const HOUR: Millis = 60 * MINUTE;
/// One day in `Millis`.
pub const DAY: Millis = 24 * HOUR;

/// The wall clock now; 0 if the clock is before 1970.
pub fn now() -> Millis {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Reads a duration the way the bots repo writes it: a whole number and one of `s`, `m`, `h`,
/// `d` (`90s`, `30m`, `24h`, `7d`).
pub fn parse_duration(text: &str) -> Option<Millis> {
    let unit = match text.chars().last()? {
        's' => SECOND,
        'm' => MINUTE,
        'h' => HOUR,
        'd' => DAY,
        _ => return None,
    };
    let number = &text[..text.len() - 1];
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    number.parse::<i64>().ok()?.checked_mul(unit)
}

/// `2026-12-09T03:12:41Z`: UTC to the second, the way the API writes times.
pub fn rfc3339(at: Millis) -> String {
    let seconds = at.div_euclid(SECOND);
    let (year, month, day) = civil_from_days(seconds.div_euclid(86_400));
    let of_day = seconds.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        of_day / 3_600,
        of_day % 3_600 / 60,
        of_day % 60
    )
}

/// Reads an RFC 3339 time, `2026-12-13T14:20:00Z` or with a fraction of a second and an offset,
/// `2026-12-13T15:20:00.123456+01:00`; the fraction is cut to milliseconds.
pub fn parse_rfc3339(text: &str) -> Option<Millis> {
    let bytes = text.as_bytes();
    if bytes.len() < 20 || !matches!(bytes[10], b'T' | b't' | b' ') {
        return None;
    }
    let number = |from: usize, to: usize| -> Option<i64> {
        let part = text.get(from..to)?;
        part.bytes().all(|b| b.is_ascii_digit()).then(|| part.parse().ok())?
    };
    let fixed = [(4, b'-'), (7, b'-'), (13, b':'), (16, b':')];
    if fixed.iter().any(|(at, sign)| bytes[*at] != *sign) {
        return None;
    }
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 {
        return None;
    }
    if second > 60 {
        return None;
    }
    let mut rest = &text[19..];
    let mut millis = 0;
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        let first: String = fraction[..digits].chars().chain("00".chars()).take(3).collect();
        millis = first.parse::<i64>().ok()?;
        rest = &fraction[digits..];
    }
    let offset = match rest {
        "Z" | "z" => 0,
        _ => {
            let sign = match rest.as_bytes().first()? {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let (hours, minutes) = (rest.get(1..3)?, rest.get(4..6)?);
            if rest.len() != 6 || rest.as_bytes()[3] != b':' {
                return None;
            }
            let digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
            if !digits(hours) || !digits(minutes) {
                return None;
            }
            sign * (hours.parse::<i64>().ok()? * HOUR + minutes.parse::<i64>().ok()? * MINUTE)
        }
    };
    let days = days_from_civil(year, month, day);
    let local = days * DAY + hour * HOUR + minute * MINUTE + second * SECOND + millis;
    Some(local - offset)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let of_era = year.rem_euclid(400);
    let march_based = (month + 9) % 12;
    let of_year = (153 * march_based + 2) / 5 + day - 1;
    let of_era_days = of_era * 365 + of_era / 4 - of_era / 100 + of_year;
    era * 146_097 + of_era_days - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let of_era = shifted.rem_euclid(146_097);
    let year_of_era = (of_era - of_era / 1_460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let march_based = (5 * of_year + 2) / 153;
    let day = of_year - (153 * march_based + 2) / 5 + 1;
    let month = if march_based < 10 {
        march_based + 3
    } else {
        march_based - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_written_in_utc_to_the_second() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(1_796_785_961_999), "2026-12-09T03:12:41Z");
        assert_eq!(rfc3339(951_868_799_000), "2000-02-29T23:59:59Z");
        assert_eq!(rfc3339(-1), "1969-12-31T23:59:59Z");
    }

    #[test]
    fn an_rfc3339_time_is_read_with_its_fraction_and_offset() {
        assert_eq!(parse_rfc3339("2026-12-09T03:12:41Z"), Some(1_796_785_961_000));
        assert_eq!(parse_rfc3339("2026-12-09T03:12:41.999Z"), Some(1_796_785_961_999));
        assert_eq!(parse_rfc3339("2026-12-09T03:12:41.9999999+00:00"), Some(1_796_785_961_999));
        assert_eq!(parse_rfc3339("2026-12-09T04:12:41.5+01:00"), Some(1_796_785_961_500));
        assert_eq!(parse_rfc3339("2026-12-08T22:12:41-05:00"), Some(1_796_785_961_000));
        assert_eq!(parse_rfc3339("2000-02-29T23:59:59Z"), Some(951_868_799_000));
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        for at in [0, 951_868_799_000, 1_796_785_961_000, -86_400_000] {
            assert_eq!(parse_rfc3339(&rfc3339(at)), Some(at), "{at}");
        }
        for bad in [
            "",
            "2026-12-09",
            "2026-12-09T03:12:41",
            "2026-13-09T03:12:41Z",
            "2026-12-09T24:00:00Z",
            "2026-12-09T03:12:41.Z",
            "2026-12-09T03:12:41+0100",
            "2026-12-09T03:12:41+01:00x",
            "2026/12/09T03:12:41Z",
            "２026-12-09T03:12:41Z",
        ] {
            assert_eq!(parse_rfc3339(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn durations_take_one_unit() {
        assert_eq!(parse_duration("90s"), Some(90 * SECOND));
        assert_eq!(parse_duration("30m"), Some(30 * MINUTE));
        assert_eq!(parse_duration("24h"), Some(DAY));
        assert_eq!(parse_duration("7d"), Some(7 * DAY));
    }

    #[test]
    fn durations_refuse_anything_else() {
        for text in [
            "",
            "h",
            "1.5h",
            "-1h",
            "1w",
            "1 h",
            "h1",
            "99999999999999999d",
        ] {
            assert_eq!(parse_duration(text), None, "{text:?}");
        }
    }
}
