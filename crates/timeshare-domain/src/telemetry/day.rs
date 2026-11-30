use crate::time::Timestamp;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::str::FromStr;

const MS_PER_DAY: u64 = 86_400_000;

/// A UTC calendar day, counted from 1970-01-01. Serialized as `"YYYY-MM-DD"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Day(pub i64);

/// A UTC calendar month. Displayed and parsed as `"YYYY-MM"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Month {
    year: i32,
    month: u8,
}

/// How far back a report looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Since {
    Lifetime,
    Days(u32),
    Months(u32),
    Date(Day),
}

#[derive(Clone, Copy)]
struct Civil {
    year: i32,
    month: u8,
    day: u8,
}

impl Civil {
    /// The one place that narrows date arithmetic; a value out of range saturates.
    fn new(year: i64, month: i64, day: i64) -> Self {
        let edge = if year < 0 { i32::MIN } else { i32::MAX };
        Self {
            year: i32::try_from(year).unwrap_or(edge),
            month: u8::try_from(month).unwrap_or(u8::MAX),
            day: u8::try_from(day).unwrap_or(u8::MAX),
        }
    }

    fn month(self) -> Month {
        Month {
            year: self.year,
            month: self.month,
        }
    }
}

// Howard Hinnant's civil-date algorithms (public domain).
fn days_from_civil(date: Civil) -> i64 {
    let (m, d) = (i64::from(date.month), i64::from(date.day));
    let y = i64::from(date.year) - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> Civil {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    Civil::new(y, m, d)
}

fn is_leap(y: i32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in_month(month: Month) -> u8 {
    match month.month {
        2 if is_leap(month.year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

fn digits<T: FromStr>(s: &str, len: usize) -> Option<T> {
    if s.len() == len && s.bytes().all(|b| b.is_ascii_digit()) {
        s.parse().ok()
    } else {
        None
    }
}

impl Day {
    /// The UTC day containing `t`.
    pub fn of(t: Timestamp) -> Self {
        Self(i64::try_from(t.0 / MS_PER_DAY).unwrap_or(i64::MAX))
    }

    /// Parses `"YYYY-MM-DD"`; `None` for malformed text or a date that does not exist.
    pub fn parse(s: &str) -> Option<Self> {
        let (month, day) = s.rsplit_once('-')?;
        let month = Month::parse(month)?;
        let day: u8 = digits(day, 2)?;
        (1..=days_in_month(month))
            .contains(&day)
            .then(|| month.day(day))
    }

    /// The month this day falls in.
    pub fn month(self) -> Month {
        civil_from_days(self.0).month()
    }

    /// `n` days earlier.
    #[must_use]
    pub fn minus_days(self, n: u32) -> Self {
        Self(self.0 - i64::from(n))
    }

    /// `n` months earlier, same day of month, clamped to the end of a shorter month.
    #[must_use]
    pub fn minus_months(self, n: u32) -> Self {
        let date = civil_from_days(self.0);
        let total = i64::from(date.year) * 12 + i64::from(date.month) - 1 - i64::from(n);
        let month = Civil::new(total.div_euclid(12), total.rem_euclid(12) + 1, 1).month();
        month.day(date.day.min(days_in_month(month)))
    }
}

impl fmt::Display for Day {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Civil { year, month, day } = civil_from_days(self.0);
        write!(f, "{year:04}-{month:02}-{day:02}")
    }
}

impl Serialize for Day {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Day {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Self::parse(&s).ok_or_else(|| serde::de::Error::custom(format!("not a day: {s}")))
    }
}

impl Month {
    /// Parses `"YYYY-MM"`.
    pub fn parse(s: &str) -> Option<Self> {
        let (y, m) = s.split_once('-')?;
        let year = digits(y, 4)?;
        let month = digits(m, 2)?;
        (1..=12).contains(&month).then_some(Self { year, month })
    }

    /// The first day of the month.
    pub fn first_day(self) -> Day {
        self.day(1)
    }

    /// The last day of the month.
    pub fn last_day(self) -> Day {
        self.day(days_in_month(self))
    }

    fn day(self, day: u8) -> Day {
        Day(days_from_civil(Civil {
            year: self.year,
            month: self.month,
            day,
        }))
    }
}

impl fmt::Display for Month {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}", self.year, self.month)
    }
}

impl Since {
    /// Parses `Nd`, `Nw`, `Nm`, `Ny` (N > 0) or `YYYY-MM-DD`.
    pub fn parse(s: &str) -> Option<Self> {
        if s.contains('-') {
            return Day::parse(s).map(Since::Date);
        }
        let unit = s.chars().last()?;
        let n: u32 = s.strip_suffix(unit)?.parse().ok()?;
        if n == 0 {
            return None;
        }
        match unit {
            'd' => Some(Self::Days(n)),
            'w' => n.checked_mul(7).map(Since::Days),
            'm' => Some(Self::Months(n)),
            'y' => n.checked_mul(12).map(Since::Months),
            _ => None,
        }
    }

    /// The first day to include, counted back from `today`; `None` for [`Since::Lifetime`].
    pub fn start(&self, today: Day) -> Option<Day> {
        match *self {
            Self::Lifetime => None,
            Self::Days(n) => Some(today.minus_days(n)),
            Self::Months(n) => Some(today.minus_months(n)),
            Self::Date(d) => Some(d),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestResult;

    #[test]
    fn day_roundtrip() -> TestResult {
        assert_eq!(Day::of(Timestamp(0)).to_string(), "1970-01-01");
        assert_eq!(
            Day::of(Timestamp(1_764_028_800_000)).to_string(),
            "2025-11-25"
        );
        let d = Day::parse("2024-02-29").ok_or("2024-02-29 is not a day")?;
        assert_eq!(d.to_string(), "2024-02-29");
        assert_eq!(Day::parse("2023-02-29"), None);
        assert_eq!(Day::parse("2023-13-01"), None);
        assert_eq!(Day::parse("nope"), None);
        let json = serde_json::to_string(&d)?;
        assert_eq!(json, r#""2024-02-29""#);
        assert_eq!(serde_json::from_str::<Day>(&json)?, d);
        Ok(())
    }

    #[test]
    fn day_minus_months_clamps() -> TestResult {
        let d = Day::parse("2026-03-31").ok_or("2026-03-31 is not a day")?;
        assert_eq!(d.minus_months(1).to_string(), "2026-02-28");
        assert_eq!(d.minus_months(12).to_string(), "2025-03-31");
        assert_eq!(d.minus_months(3).to_string(), "2025-12-31");
        assert_eq!(d.minus_days(31).to_string(), "2026-02-28");
        Ok(())
    }

    #[test]
    fn month_display_parse_and_bounds() -> TestResult {
        let m = Day::parse("2024-02-10")
            .ok_or("2024-02-10 is not a day")?
            .month();
        assert_eq!(m.to_string(), "2024-02");
        assert_eq!(Month::parse("2024-02"), Some(m));
        assert_eq!(Month::parse("2024-13"), None);
        assert_eq!(m.first_day().to_string(), "2024-02-01");
        assert_eq!(m.last_day().to_string(), "2024-02-29");
        assert!(m < Month::parse("2024-03").ok_or("2024-03 is not a month")?);
        Ok(())
    }

    #[test]
    fn since_parse() -> TestResult {
        assert_eq!(Since::parse("30d"), Some(Since::Days(30)));
        assert_eq!(Since::parse("2w"), Some(Since::Days(14)));
        assert_eq!(Since::parse("3m"), Some(Since::Months(3)));
        assert_eq!(Since::parse("1y"), Some(Since::Months(12)));
        assert_eq!(
            Since::parse("2026-10-01"),
            Some(Since::Date(
                Day::parse("2026-10-01").ok_or("2026-10-01 is not a day")?
            ))
        );
        assert_eq!(Since::parse("0d"), None);
        assert_eq!(Since::parse("x"), None);
        assert_eq!(Since::parse("5q"), None);
        assert_eq!(Since::parse(""), None);
        assert_eq!(Since::parse("2026-02-30"), None);
        let today = Day::parse("2026-11-25").ok_or("2026-11-25 is not a day")?;
        assert_eq!(Since::Lifetime.start(today), None);
        assert_eq!(
            Since::Days(30).start(today),
            Some(Day::parse("2026-10-26").ok_or("2026-10-26 is not a day")?)
        );
        assert_eq!(
            Since::Months(3).start(today),
            Some(Day::parse("2026-08-25").ok_or("2026-08-25 is not a day")?)
        );
        Ok(())
    }
}

#[cfg(test)]
mod properties {
    use super::*;
    use proptest::prelude::*;

    // 0000-01-01 ..= 9999-12-31, the range that `YYYY-MM-DD` can express.
    const FIRST: i64 = -719_528;
    const LAST: i64 = 2_932_896;

    fn month_number(day: Day) -> i64 {
        let month = day.month();
        i64::from(month.year) * 12 + i64::from(month.month)
    }

    proptest! {
        #[test]
        fn a_day_parses_back_from_its_text(n in FIRST..=LAST) {
            let day = Day(n);
            prop_assert_eq!(Day::parse(&day.to_string()), Some(day));
        }

        #[test]
        fn civil_and_day_number_are_inverse(n in -100_000_000_i64..100_000_000) {
            let date = civil_from_days(n);
            prop_assert!((1..=12).contains(&date.month));
            prop_assert!((1..=days_in_month(date.month())).contains(&date.day));
            prop_assert_eq!(days_from_civil(date), n);
        }

        #[test]
        fn consecutive_days_are_consecutive_dates(n in FIRST..LAST) {
            let (today, tomorrow) = (Day(n), Day(n + 1));
            prop_assert!(today.to_string() < tomorrow.to_string());
            prop_assert!(today.month() <= tomorrow.month());
        }

        #[test]
        fn a_month_parses_back_and_bounds_its_days(n in FIRST..=LAST) {
            let day = Day(n);
            let month = day.month();
            prop_assert_eq!(Month::parse(&month.to_string()), Some(month));
            prop_assert!(month.first_day() <= day && day <= month.last_day());
            prop_assert_eq!(month.first_day().month(), month);
            prop_assert_eq!(month.last_day().month(), month);
            prop_assert_ne!(Day(month.last_day().0 + 1).month(), month);
        }

        #[test]
        fn minus_months_lands_in_the_month_n_earlier(n in 0_i64..=LAST, back in 0_u32..2400) {
            let day = Day(n);
            let earlier = day.minus_months(back);
            prop_assert!(earlier <= day);
            prop_assert_eq!(month_number(day) - month_number(earlier), i64::from(back));
        }

        #[test]
        fn day_and_month_parse_never_panic(text in "\\PC{0,12}") {
            let _ = Day::parse(&text);
            let _ = Month::parse(&text);
        }

        #[test]
        fn since_parse_never_panics(text in "\\PC{0,12}") {
            let _ = Since::parse(&text);
        }

        #[test]
        fn since_parse_reads_a_count_and_a_unit(n in 1_u32..=1_000_000, unit in "[dwmy]") {
            let expected = match unit.as_str() {
                "d" => Since::Days(n),
                "w" => Since::Days(n * 7),
                "m" => Since::Months(n),
                _ => Since::Months(n * 12),
            };
            prop_assert_eq!(Since::parse(&format!("{n}{unit}")), Some(expected));
        }

        #[test]
        fn since_parse_refuses_an_unknown_unit(n in 1_u32..=1_000_000, unit in "[^dwmy0-9]") {
            let text = format!("{n}{unit}");
            prop_assert_eq!(Since::parse(&text), None);
        }
    }
}
