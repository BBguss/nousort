//! Calendar dates without a time zone: unix time to date (UTC), weekdays and
//! day numbers. The app hands in local times; everything here is plain
//! arithmetic on the proleptic Gregorian calendar.

use serde::{Deserialize, Serialize};

/// A date and time of day as a clock on the wall shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct DateTime {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

impl DateTime {
    /// `None` when this is no real date or time (2026-02-30, 24:00).
    pub fn new(year: i64, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> Option<DateTime> {
        let ok = (1..=9999).contains(&year)
            && (1..=12).contains(&month)
            && (1..=days_in_month(year, month)).contains(&day)
            && hour < 24
            && minute < 60
            && second < 60;
        ok.then_some(DateTime { year, month, day, hour, minute, second })
    }

    /// The UTC date and time of a unix timestamp.
    pub fn utc(secs: i64) -> DateTime {
        let (year, month, day) = date_of(secs.div_euclid(86_400));
        let s = secs.rem_euclid(86_400) as u32;
        DateTime { year, month, day, hour: s / 3600, minute: s / 60 % 60, second: s % 60 }
    }

    /// Days since 1970-01-01, the inverse of [`date_of`].
    pub fn day_number(&self) -> i64 {
        let y = self.year - i64::from(self.month <= 2);
        let era = y.div_euclid(400);
        let yoe = y.rem_euclid(400);
        let m = i64::from(self.month);
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(self.day) - 1;
        era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
    }

    /// 0 = Monday … 6 = Sunday.
    pub fn weekday(&self) -> u32 {
        weekday_of(self.day_number())
    }

    /// Minutes since midnight.
    pub fn minute_of_day(&self) -> u32 {
        self.hour * 60 + self.minute
    }
}

/// Weekday of a day number, 0 = Monday (1970-01-01 was a Thursday).
pub fn weekday_of(day_number: i64) -> u32 {
    (day_number + 3).rem_euclid(7) as u32
}

/// Year, month and day of a day number (Howard Hinnant's civil_from_days).
pub fn date_of(day_number: i64) -> (i64, u32, u32) {
    let z = day_number + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month as u32, day)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => 31,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_dates() {
        // 2026-11-15T09:31:12Z
        let d = DateTime::utc(1_794_735_072);
        assert_eq!(d, DateTime::new(2026, 11, 15, 9, 31, 12).unwrap());
        assert_eq!(d.weekday(), 6, "a Sunday");
        assert_eq!(d.minute_of_day(), 9 * 60 + 31);
        assert_eq!(DateTime::utc(1_709_164_800), DateTime::new(2024, 2, 29, 0, 0, 0).unwrap());
        assert_eq!(DateTime::utc(-1), DateTime::new(1969, 12, 31, 23, 59, 59).unwrap());
    }

    #[test]
    fn day_numbers_round_trip() {
        for n in (-150_000..150_000).step_by(37) {
            let (y, m, d) = date_of(n);
            let t = DateTime::new(y, m, d, 0, 0, 0).unwrap();
            assert_eq!(t.day_number(), n, "{y}-{m}-{d}");
            assert_eq!((y, m), crate::rules::year_month_utc(n * 86_400));
        }
    }

    #[test]
    fn impossible_dates_refused() {
        assert!(DateTime::new(2026, 2, 29, 0, 0, 0).is_none());
        assert!(DateTime::new(2026, 13, 1, 0, 0, 0).is_none());
        assert!(DateTime::new(0, 1, 1, 0, 0, 0).is_none());
        assert!(DateTime::new(2026, 1, 1, 24, 0, 0).is_none());
        assert!(DateTime::new(1900, 2, 29, 0, 0, 0).is_none());
        assert!(DateTime::new(2000, 2, 29, 0, 0, 0).is_some());
    }
}
