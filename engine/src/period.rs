//! A pay period is a calendar month. In JSON it is "2026-12".

use crate::text::{Text, month_name};
use chrono::{Datelike, NaiveDate};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};
use std::{fmt, str::FromStr};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Period {
    pub year: i32,
    pub month: u32,
}

impl Period {
    pub fn new(year: i32, month: u32) -> Option<Self> {
        (1..=12).contains(&month).then_some(Self { year, month })
    }

    pub fn of(date: NaiveDate) -> Self {
        Self { year: date.year(), month: date.month() }
    }

    pub fn start(self) -> NaiveDate {
        NaiveDate::from_ymd_opt(self.year, self.month, 1).unwrap_or(NaiveDate::MIN)
    }

    pub fn end(self) -> NaiveDate {
        self.next().start().pred_opt().unwrap_or(NaiveDate::MAX)
    }

    pub fn days(self) -> u32 {
        self.end().day()
    }

    pub fn next(self) -> Self {
        if self.month == 12 { Self { year: self.year + 1, month: 1 } } else { Self { year: self.year, month: self.month + 1 } }
    }

    pub fn prev(self) -> Self {
        if self.month == 1 { Self { year: self.year - 1, month: 12 } } else { Self { year: self.year, month: self.month - 1 } }
    }

    /// Months from `self` to `later` (0 for the same month, negative when `later` comes first).
    pub fn months_until(self, later: Self) -> i32 {
        (later.year - self.year) * 12 + later.month as i32 - self.month as i32
    }

    /// The month `n` months after this one (`n` may be negative).
    pub fn plus(self, n: i32) -> Self {
        let index = self.year * 12 + self.month as i32 - 1 + n;
        Self { year: index.div_euclid(12), month: index.rem_euclid(12) as u32 + 1 }
    }

    pub fn contains(self, date: NaiveDate) -> bool {
        self.start() <= date && date <= self.end()
    }

    /// "December 2026" / "ديسمبر 2026".
    pub fn label(self) -> Text {
        let m = month_name(self.month);
        Text::new(format!("{} {}", m.en, self.year), format!("{} {}", m.ar, self.year))
    }

    /// The WPS salary month: MMYYYY.
    pub fn mmyyyy(self) -> String {
        format!("{:02}{:04}", self.month, self.year)
    }
}

impl fmt::Display for Period {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}", self.year, self.month)
    }
}

impl FromStr for Period {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (y, m) = s.split_once('-').ok_or_else(|| format!("{s:?} is not YYYY-MM"))?;
        let year = y.parse().map_err(|_| format!("{s:?} is not YYYY-MM"))?;
        let month = m.parse().map_err(|_| format!("{s:?} is not YYYY-MM"))?;
        if y.len() != 4 || m.len() != 2 {
            return Err(format!("{s:?} is not YYYY-MM"));
        }
        Self::new(year, month).ok_or_else(|| format!("{s:?} has no such month"))
    }
}

impl Serialize for Period {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Period {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?.parse().map_err(D::Error::custom)
    }
}

#[cfg(feature = "openapi")]
impl utoipa::PartialSchema for Period {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        utoipa::openapi::ObjectBuilder::new()
            .schema_type(utoipa::openapi::schema::Type::String)
            .pattern(Some(r"^\d{4}-\d{2}$"))
            .examples([serde_json::json!("2026-12")])
            .description(Some("A calendar month, YYYY-MM"))
            .into()
    }
}

#[cfg(feature = "openapi")]
impl utoipa::ToSchema for Period {}

/// Every day from `from` to `to`, both included.
pub fn days(from: NaiveDate, to: NaiveDate) -> impl Iterator<Item = NaiveDate> {
    from.iter_days().take_while(move |d| *d <= to)
}

/// Days from `from` to `to`, both included; 0 when `to` is before `from`.
pub fn span(from: NaiveDate, to: NaiveDate) -> u32 {
    u32::try_from((to - from).num_days() + 1).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn months_have_their_lengths_and_neighbours() {
        let feb = Period::new(2028, 2).unwrap();
        assert_eq!(feb.days(), 29);
        assert_eq!(Period::new(2026, 12).unwrap().next(), Period::new(2027, 1).unwrap());
        assert_eq!(Period::new(2026, 1).unwrap().prev(), Period::new(2025, 12).unwrap());
        assert_eq!("2026-12".parse::<Period>().unwrap().mmyyyy(), "122026");
        assert!("2026-13".parse::<Period>().is_err());
        assert!("26-1".parse::<Period>().is_err());
        assert_eq!(serde_json::to_string(&feb).unwrap(), "\"2028-02\"");
    }

    #[test]
    fn month_arithmetic_crosses_years() {
        let dec = Period::new(2026, 12).unwrap();
        assert_eq!(dec.plus(1), Period::new(2027, 1).unwrap());
        assert_eq!(dec.plus(-14), Period::new(2025, 10).unwrap());
        assert_eq!(dec.plus(-12), Period::new(2025, 12).unwrap());
        assert_eq!(Period::new(2025, 10).unwrap().months_until(dec), 14);
        assert_eq!(dec.months_until(Period::new(2025, 10).unwrap()), -14);
        for n in -40..40 {
            assert_eq!(dec.months_until(dec.plus(n)), n);
        }
    }
}
