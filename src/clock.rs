//! What time it is. "Today" is always the day in the UAE (UTC+4, no daylight saving), never the server's own day:
//! a server in Frankfurt would otherwise start the 1st of the month four hours late.
//!
//! One definition for the whole program. Tests fix the day through [`crate::config::Config::today`], so that the
//! seeded story and the answers about it do not move with the calendar.

use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, Utc};

/// The UAE is four hours ahead of UTC all year.
pub const UAE_OFFSET_HOURS: i64 = 4;

/// Local UAE wall-clock time for a UTC instant.
pub fn uae(at: DateTime<Utc>) -> NaiveDateTime {
    (at + Duration::hours(UAE_OFFSET_HOURS)).naive_utc()
}

/// The UTC instant of a UAE wall-clock time.
pub fn from_uae(local: NaiveDateTime) -> DateTime<Utc> {
    (local - Duration::hours(UAE_OFFSET_HOURS)).and_utc()
}

/// Today in the UAE, from the real clock.
pub fn uae_today() -> NaiveDate {
    uae(Utc::now()).date()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn the_uae_day_starts_four_hours_before_utc() {
        let late_evening_utc = Utc.with_ymd_and_hms(2026, 11, 30, 20, 30, 0).single().unwrap_or_default();
        assert_eq!(uae(late_evening_utc).date(), NaiveDate::from_ymd_opt(2026, 12, 1).unwrap_or_default());
        let early_utc = Utc.with_ymd_and_hms(2026, 12, 1, 19, 59, 59).single().unwrap_or_default();
        assert_eq!(uae(early_utc).date(), NaiveDate::from_ymd_opt(2026, 12, 1).unwrap_or_default());
        assert_eq!(from_uae(uae(early_utc)), early_utc);
    }
}
