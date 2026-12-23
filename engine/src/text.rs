//! Words that people read, always in both languages. The engine writes its explanations once, here,
//! so that the web app, the PDF and the API say the same thing.

use crate::money;
use rust_decimal::{Decimal, prelude::ToPrimitive};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Text {
    pub en: String,
    pub ar: String,
}

impl Text {
    pub fn new(en: impl Into<String>, ar: impl Into<String>) -> Self {
        Self { en: en.into(), ar: ar.into() }
    }

    pub fn get(&self, arabic: bool) -> &str {
        if arabic { &self.ar } else { &self.en }
    }
}

/// `t!("Basic salary", "الراتب الأساسي")`, or with format arguments shared by both sides.
#[macro_export]
macro_rules! t {
    ($en:expr, $ar:expr $(,)?) => {
        $crate::text::Text::new($en, $ar)
    };
}

/// A noun that is counted: English for one and for many, and the five forms an Arabic count takes: one, two, the
/// plural from three to ten, the singular with the accusative ending from eleven to ninety-nine, and the plain
/// singular otherwise (0, 100, 2.5).
pub struct Noun {
    en: (&'static str, &'static str),
    ar: [&'static str; 5],
}

pub const DAYS: Noun = Noun { en: ("day", "days"), ar: ["يوم واحد", "يومان", "أيام", "يومًا", "يوم"] };
pub const HOURS: Noun = Noun { en: ("hour", "hours"), ar: ["ساعة واحدة", "ساعتان", "ساعات", "ساعة", "ساعة"] };
pub const MONTHS: Noun = Noun { en: ("month", "months"), ar: ["شهر واحد", "شهران", "أشهر", "شهرًا", "شهر"] };
pub const YEARS: Noun = Noun { en: ("year", "years"), ar: ["سنة واحدة", "سنتان", "سنوات", "سنة", "سنة"] };

/// "1 day", "15 days" and "يوم واحد", "15 يومًا".
pub fn count(n: impl Into<Decimal>, noun: &Noun) -> Text {
    let n = n.into();
    let plain = money::num(n);
    let english = if n == Decimal::ONE { format!("1 {}", noun.en.0) } else { format!("{plain} {}", noun.en.1) };
    let whole = n.fract().is_zero();
    let arabic = match (n % Decimal::ONE_HUNDRED).to_u32() {
        _ if n == Decimal::ONE => noun.ar[0].to_owned(),
        _ if n == Decimal::TWO => noun.ar[1].to_owned(),
        Some(3..=10) if whole => format!("{plain} {}", noun.ar[2]),
        Some(11..=99) if whole => format!("{plain} {}", noun.ar[3]),
        _ => format!("{plain} {}", noun.ar[4]),
    };
    Text::new(english, arabic)
}

const MONTHS_EN: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const MONTHS_AR: [&str; 12] =
    ["يناير", "فبراير", "مارس", "أبريل", "مايو", "يونيو", "يوليو", "أغسطس", "سبتمبر", "أكتوبر", "نوفمبر", "ديسمبر"];

pub fn month_name(month: u32) -> Text {
    let i = (month.clamp(1, 12) - 1) as usize;
    Text::new(MONTHS_EN[i], MONTHS_AR[i])
}

/// "2 Dec 2026" and "2 ديسمبر 2026".
pub fn date(d: chrono::NaiveDate) -> Text {
    use chrono::Datelike;
    let m = month_name(d.month());
    Text::new(format!("{} {} {}", d.day(), &m.en[..3], d.year()), format!("{} {} {}", d.day(), m.ar, d.year()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_read_well_in_both_languages() {
        let d = chrono::NaiveDate::from_ymd_opt(2026, 12, 2).unwrap();
        assert_eq!(date(d), Text::new("2 Dec 2026", "2 ديسمبر 2026"));
        assert_eq!(month_name(13).en, "December");
    }

    #[test]
    fn counted_nouns_take_their_forms() {
        let days = |n: Decimal| {
            let t = count(n, &DAYS);
            (t.en, t.ar)
        };
        let pair = |en: &str, ar: &str| (en.to_owned(), ar.to_owned());
        assert_eq!(days(Decimal::ZERO), pair("0 days", "0 يوم"));
        assert_eq!(days(Decimal::ONE), pair("1 day", "يوم واحد"));
        assert_eq!(days(Decimal::TWO), pair("2 days", "يومان"));
        assert_eq!(days(Decimal::from(10)), pair("10 days", "10 أيام"));
        assert_eq!(days(Decimal::from(11)), pair("11 days", "11 يومًا"));
        assert_eq!(days(Decimal::from(100)), pair("100 days", "100 يوم"));
        assert_eq!(days(Decimal::from(103)), pair("103 days", "103 أيام"));
        assert_eq!(days(Decimal::new(25, 1)), pair("2.5 days", "2.5 يوم"));
        assert_eq!(count(Decimal::from(12), &MONTHS).ar, "12 شهرًا");
        assert_eq!(count(Decimal::from(3), &YEARS).ar, "3 سنوات");
    }
}
