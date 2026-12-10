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

#[cfg(test)]
mod tests {
    use super::*;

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
