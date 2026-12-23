//! The dates of the demo's story, worked out from the day it is written for: the open month is today's month in the
//! UAE and the fourteen months before it are locked history. Pure, so that a fast test can write the plan for every
//! day of several years and check that each fact lies in the past and each plan in the future.

use chrono::{Datelike, Days, Months, NaiveDate};
use ratib_engine::{Period, leave, rules::RuleSet};
use rust_decimal::{Decimal, prelude::ToPrimitive};
use std::collections::HashSet;

/// A public holiday of the demo's calendar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Holiday {
    pub day: NaiveDate,
    pub name: &'static str,
    pub name_ar: &'static str,
    pub hijri: bool,
    /// False for a day that is not announced yet (a forecast).
    pub confirmed: bool,
}

type Name = (&'static str, &'static str);
const NEW_YEAR: Name = ("New Year's Day", "رأس السنة الميلادية");
const FITR: Name = ("Eid al-Fitr", "عيد الفطر");
const ARAFAT: Name = ("Arafat Day", "يوم عرفة");
const ADHA: Name = ("Eid al-Adha", "عيد الأضحى");
const HIJRI: Name = ("Hijri New Year", "رأس السنة الهجرية");
const MAWLID: Name = ("The Prophet's Birthday", "المولد النبوي الشريف");
const NATIONAL: Name = ("National Day", "عيد الاتحاد");

pub(crate) fn day(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).unwrap_or(NaiveDate::MIN)
}

fn holiday(day: NaiveDate, (name, name_ar): Name, hijri: bool, confirmed: bool) -> Holiday {
    Holiday { day, name, name_ar, hijri, confirmed }
}

/// The days of Cabinet Resolution No. 27 of 2024 as announced for each year. Hijri days follow the moon and are
/// announced shortly before; the Hijri days of 2027 are forecasts.
fn announced(year: i32) -> Option<Vec<Holiday>> {
    let (f, t) = (false, true);
    Some(match year {
        2025 => vec![
            holiday(day(2025, 1, 1), NEW_YEAR, f, t),
            holiday(day(2025, 3, 30), FITR, t, t),
            holiday(day(2025, 3, 31), FITR, t, t),
            holiday(day(2025, 4, 1), FITR, t, t),
            holiday(day(2025, 6, 5), ARAFAT, t, t),
            holiday(day(2025, 6, 6), ADHA, t, t),
            holiday(day(2025, 6, 7), ADHA, t, t),
            holiday(day(2025, 6, 8), ADHA, t, t),
            holiday(day(2025, 6, 27), HIJRI, t, t),
            holiday(day(2025, 9, 5), MAWLID, t, t),
            holiday(day(2025, 12, 1), NATIONAL, f, t),
            holiday(day(2025, 12, 2), NATIONAL, f, t),
        ],
        2026 => vec![
            holiday(day(2026, 1, 1), NEW_YEAR, f, t),
            holiday(day(2026, 3, 19), FITR, t, t),
            holiday(day(2026, 3, 20), FITR, t, t),
            holiday(day(2026, 3, 21), FITR, t, t),
            holiday(day(2026, 3, 22), FITR, t, t),
            holiday(day(2026, 5, 26), ARAFAT, t, t),
            holiday(day(2026, 5, 27), ADHA, t, t),
            holiday(day(2026, 5, 28), ADHA, t, t),
            holiday(day(2026, 5, 29), ADHA, t, t),
            holiday(day(2026, 6, 15), HIJRI, t, t),
            holiday(day(2026, 8, 28), MAWLID, t, t),
            holiday(day(2026, 12, 2), NATIONAL, f, t),
            holiday(day(2026, 12, 3), NATIONAL, f, t),
        ],
        2027 => vec![
            holiday(day(2027, 1, 1), NEW_YEAR, f, t),
            holiday(day(2027, 3, 9), FITR, t, f),
            holiday(day(2027, 3, 10), FITR, t, f),
            holiday(day(2027, 3, 11), FITR, t, f),
            holiday(day(2027, 5, 15), ARAFAT, t, f),
            holiday(day(2027, 5, 16), ADHA, t, f),
            holiday(day(2027, 5, 17), ADHA, t, f),
            holiday(day(2027, 5, 18), ADHA, t, f),
            holiday(day(2027, 6, 6), HIJRI, t, f),
            holiday(day(2027, 8, 15), MAWLID, t, f),
            holiday(day(2027, 12, 2), NATIONAL, f, t),
            holiday(day(2027, 12, 3), NATIONAL, f, t),
        ],
        _ => return None,
    })
}

/// Julian day number of a day of the tabular Islamic calendar (civil epoch).
fn hijri_jdn(year: i64, month: i64, day: i64) -> i64 {
    day + (295 * (month - 1) + 9) / 10 + (year - 1) * 354 + (3 + 11 * year).div_euclid(30) + 1_948_439
}

/// A day of the tabular Islamic calendar as a Gregorian date. The calendar the UAE uses follows the moon sighting,
/// which can be a day or two away from this arithmetic one: good for a forecast, not for a payslip.
pub fn hijri_to_gregorian(year: i64, month: i64, day: i64) -> Option<NaiveDate> {
    NaiveDate::from_num_days_from_ce_opt(i32::try_from(hijri_jdn(year, month, day) - 1_721_425).ok()?)
}

/// A year with no announced days: the fixed days, and the Hijri days forecast from the tabular calendar, all of them
/// marked as not confirmed.
fn forecast(year: i32) -> Vec<Holiday> {
    let mut out = vec![
        holiday(day(year, 1, 1), NEW_YEAR, false, false),
        holiday(day(year, 12, 2), NATIONAL, false, false),
        holiday(day(year, 12, 3), NATIONAL, false, false),
    ];
    let around = (i64::from(year) - 622) * 33 / 32;
    let hijri_days: [(i64, i64, Name); 9] = [
        (1, 1, HIJRI),
        (3, 12, MAWLID),
        (10, 1, FITR),
        (10, 2, FITR),
        (10, 3, FITR),
        (12, 9, ARAFAT),
        (12, 10, ADHA),
        (12, 11, ADHA),
        (12, 12, ADHA),
    ];
    for hijri_year in around - 2..=around + 2 {
        for (month, d, name) in hijri_days {
            if let Some(g) = hijri_to_gregorian(hijri_year, month, d)
                && g.year() == year
            {
                out.push(holiday(g, name, true, false));
            }
        }
    }
    out
}

/// The holidays of the given years, in order, one per day.
pub fn holidays(years: std::ops::RangeInclusive<i32>) -> Vec<Holiday> {
    let mut all: Vec<Holiday> = years.flat_map(|y| announced(y).unwrap_or_else(|| forecast(y))).collect();
    all.sort_by_key(|h| h.day);
    all.dedup_by_key(|h| h.day);
    all
}

/// Site staff rest on Friday; offices on Saturday and Sunday. 0 = Monday.
pub const SITE_REST: &[u32] = &[4];
pub const OFFICE_REST: &[u32] = &[5, 6];

/// The story, written for `today`.
pub struct Plan {
    /// The day the story is written for: today in the UAE. Facts of the open month lie before it.
    pub today: NaiveDate,
    /// The month in draft.
    pub open: Period,
    /// The first of the fourteen locked months.
    pub first: Period,
    pub holidays: Vec<Holiday>,
    off: HashSet<NaiveDate>,
}

impl Plan {
    pub fn for_day(today: NaiveDate) -> Self {
        let open = Period::of(today);
        let first = open.plus(-14);
        let holidays = holidays(first.year..=open.year + 1);
        let off = holidays.iter().map(|h| h.day).collect();
        Self { today, open, first, holidays, off }
    }

    /// The fourteen months of history, oldest first.
    pub fn history(&self) -> impl Iterator<Item = Period> + '_ {
        (0..14).map(|n| self.first.plus(n))
    }

    pub fn off(&self) -> &HashSet<NaiveDate> {
        &self.off
    }

    pub fn holidays_in(&self, month: Period) -> Vec<NaiveDate> {
        self.holidays.iter().map(|h| h.day).filter(|d| month.contains(*d)).collect()
    }

    /// `d`, or the first day after it that is neither a rest day nor a holiday.
    pub fn working(&self, mut d: NaiveDate, rest: &[u32]) -> NaiveDate {
        while rest.contains(&d.weekday().num_days_from_monday()) || self.off.contains(&d) {
            d = d.succ_opt().unwrap_or(d);
        }
        d
    }

    /// The longer-serving get a raise in the seventh month of the history: two contract versions.
    pub fn raise_on(&self) -> NaiveDate {
        self.first.plus(6).start()
    }

    /// Resignations and contracts that ended during the history.
    pub fn leavers(&self) -> [(NaiveDate, &'static str); 5] {
        let on = |months: i32, d: u32| {
            let m = self.open.plus(months);
            day(m.year, m.month, d.min(m.days()))
        };
        [
            (on(-10, 27), "Resignation"),
            (on(-8, 31), "End of contract"),
            (on(-6, 15), "Resignation"),
            (on(-4, 31), "Moved abroad"),
            (on(-2, 12), "End of contract"),
        ]
    }

    /// A maternity leave of 45 days in the history.
    pub fn maternity(&self) -> (NaiveDate, NaiveDate) {
        let from = self.open.plus(-7).start() + Days::new(3);
        (from, from + Days::new(44))
    }

    /// Bilal Qureshi's advance in the history: first instalment month and the day it was granted.
    pub fn history_advance(&self) -> (Period, NaiveDate) {
        let granted = self.open.plus(-10);
        (self.open.plus(-9), day(granted.year, granted.month, 20))
    }

    /// The month in which the bank rejected one Abu Dhabi salary, paid again a few days later.
    pub fn bounced(&self) -> Period {
        self.open.plus(-9)
    }

    /// The month whose Abu Dhabi file went out a day after the due date.
    pub fn late(&self) -> Period {
        self.open.plus(-4)
    }

    /// Ahmed Fahmy's anniversary of service lies six months away from his sick leave, so that the leave stays in one
    /// year of service whatever the month.
    pub fn ahmed_join(&self) -> NaiveDate {
        day(2017, self.open.plus(6).month, 20)
    }

    /// Ahmed Fahmy's sick leave: the last fifteen days of last month (full pay, locked) and the first twelve of this
    /// month (half pay). The open month's part may reach past today: a medical certificate covers the days ahead.
    pub fn ahmed_sick(&self) -> [(NaiveDate, NaiveDate); 2] {
        let last = self.open.prev().end();
        [(last - Days::new(14), last), (self.open.start(), self.open.start() + Days::new(11))]
    }

    /// Kristine Bautista joins in the middle of the open month (a plan: it may still be ahead).
    pub fn kristine_join(&self) -> NaiveDate {
        self.working(self.open.start() + Days::new(13), SITE_REST)
    }

    /// Suresh Pillai resigned; his last day is the 18th (a notice period: it may still be ahead).
    pub fn suresh_last(&self) -> NaiveDate {
        self.open.start() + Days::new(17)
    }

    /// The first holiday of the open month that is over, if any.
    pub fn past_holiday(&self) -> Option<NaiveDate> {
        self.holidays_in(self.open).into_iter().find(|d| *d < self.today)
    }

    /// Bilal Qureshi worked on a public holiday: one of the open month that is over, or else the latest one of a locked
    /// month, sent late (then it is paid as a correction). The flag says which.
    pub fn bilal_holiday(&self) -> (NaiveDate, bool) {
        if let Some(d) = self.past_holiday() {
            return (d, false);
        }
        let start = self.open.start();
        let latest = self.holidays.iter().map(|h| h.day).filter(|d| *d < start).max().unwrap_or(start);
        (latest, true)
    }

    /// Bilal Qureshi's overtime this month: three shifts before today, one of them beyond the daily limit.
    pub fn bilal_overtime(&self) -> Vec<(NaiveDate, &'static str, &'static str, &'static str)> {
        let Some(base) = self.today.checked_sub_days(Days::new(3)).map(|d| d.min(self.open.start() + Days::new(7))) else {
            return Vec::new();
        };
        if base < self.open.start() {
            return Vec::new();
        }
        let d1 = self.working(base, SITE_REST);
        let d2 = self.working(d1 + Days::new(1), SITE_REST);
        let d3 = self.working(d2 + Days::new(1), SITE_REST);
        [
            (d1, "overtime", "2", "Night shift handover"),
            (d2, "overtime", "3.5", "Emergency repair, extended shift"),
            (d3, "night_overtime", "2", "Night maintenance window"),
        ]
        .into_iter()
        .filter(|(d, ..)| *d < self.today && self.open.contains(*d))
        .collect()
    }

    /// A day of overtime for the `i`-th person of the site, if it is over.
    pub fn site_overtime(&self, i: usize) -> Option<NaiveDate> {
        let d = self.working(self.open.start() + Days::new(5 + (i as u64 % 10)), SITE_REST);
        (d < self.today && self.open.contains(d)).then_some(d)
    }

    /// Two days of absence without leave, before today.
    pub fn absences(&self) -> Vec<NaiveDate> {
        let d1 = self.working(self.open.start() + Days::new(14), SITE_REST);
        let d2 = self.working(d1 + Days::new(1), SITE_REST);
        if d2 < self.today && self.open.contains(d2) {
            return vec![d1, d2];
        }
        let mut found = Vec::new();
        let mut d = self.today.pred_opt().unwrap_or(self.today);
        while d >= self.open.start() && found.len() < 2 {
            if self.working(d, SITE_REST) == d {
                found.push(d);
            }
            d = d.pred_opt().unwrap_or(NaiveDate::MIN);
        }
        found.reverse();
        if found.len() == 2 { found } else { Vec::new() }
    }

    /// Rahul Menon's promotion counts from the first of last month and was approved on the 8th of this month, or today
    /// if that is earlier.
    pub fn promotion(&self) -> (NaiveDate, NaiveDate) {
        (self.open.prev().start(), (self.open.start() + Days::new(7)).min(self.today))
    }

    /// Paolo Reyes's advance was granted on the 26th of last month; it is recovered from this month on.
    pub fn advance_granted(&self) -> NaiveDate {
        self.open.prev().start() + Days::new(25)
    }

    /// The day the requests that wait for a decision were made.
    pub fn requests_made(&self) -> NaiveDate {
        (self.open.start() + Days::new(13)).min(self.today)
    }

    /// Leave requested by Priya Nair's team, waiting for her: in the next month, so still ahead all month.
    pub fn team_leave(&self, i: usize) -> (NaiveDate, NaiveDate) {
        let from = self.working(self.open.next().start() + Days::new(3 + 7 * i as u64), SITE_REST);
        (from, from + Days::new(4))
    }

    /// Priya Nair's own request, waiting for HR: in the next month.
    pub fn own_leave(&self) -> (NaiveDate, NaiveDate) {
        // Four days, whatever the weekday and the holidays: her balance shows four days waiting.
        let from = self.working(self.open.next().start() + Days::new(14), OFFICE_REST);
        (from, from + Days::new(3))
    }

    /// The `k`-th of three approved leaves at the end of the open month (office days), so that the calendar of the
    /// month shows who is away. They may have started already; the last one runs into the next month.
    pub fn month_end_leave(&self, k: usize) -> (NaiveDate, NaiveDate) {
        let from = self.working(self.open.end() - Days::new(9 - 2 * k as u64), OFFICE_REST);
        (from, from + Days::new(3 + k as u64))
    }

    /// The `k`-th of two requests for the end of the open month that wait for a decision: always ahead.
    pub fn month_end_request(&self, k: usize) -> (NaiveDate, NaiveDate) {
        let from = self.working((self.today + Days::new(2)).max(self.open.end() - Days::new(4)) + Days::new(k as u64), OFFICE_REST);
        (from, from + Days::new(3))
    }

    /// Every year's main annual leave of the `i`-th person, up to the open month (not into it), as (first day, last
    /// day, days). Most people take their leave each year and keep a few days in hand, so nobody in the demo carries
    /// years of leave never taken: each leave uses what was earned by its first day, less 8 to 16 days kept (and less
    /// the leave before it), at most 30 days, and none starts in the first six months of service.
    /// A leave that would touch `avoid` (days of the person's story) moves to just after it, or is left out.
    pub fn yearly_leave(
        &self,
        i: usize,
        join: NaiveDate,
        last_day: Option<NaiveDate>,
        rest: &[u32],
        rules: &RuleSet,
        avoid: Option<(NaiveDate, NaiveDate)>,
    ) -> Vec<(NaiveDate, NaiveDate, i32)> {
        const MONTHS: [u32; 12] = [7, 8, 12, 6, 7, 4, 8, 10, 12, 1, 7, 3];
        let keep = Decimal::from(8 + (i as i64 * 5) % 9);
        let month = MONTHS[i % MONTHS.len()];
        let settled = join.checked_add_months(Months::new(6)).unwrap_or(join);
        let mut taken = Decimal::ZERO;
        let mut out: Vec<(NaiveDate, NaiveDate, i32)> = Vec::new();
        for year in join.year()..=self.open.year {
            let mut start = self.working(day(year, month, 2 + (i as u32 % 20)), rest);
            let mut leave = leave_from(start, join, rules, taken, keep);
            if let (Some((a, b)), Some((_, end, _))) = (avoid, leave)
                && start <= b
                && a <= end
            {
                start = self.working(b.succ_opt().unwrap_or(b), rest);
                leave = leave_from(start, join, rules, taken, keep);
            }
            let Some((start, end, days)) = leave else { continue };
            let after_last = out.last().is_none_or(|l| l.1 < start);
            if start < settled || end >= self.open.start() || last_day.is_some_and(|l| end > l) || !after_last {
                continue;
            }
            taken += Decimal::from(days);
            out.push((start, end, days));
        }
        out
    }
}

/// A leave from `start` of what was earned by then, less what was taken and what is kept: at least 5 days, at most 30.
/// Rest days and holidays inside it count, as the rule set of the demo says (`annual_leave.counts_days_off`).
fn leave_from(start: NaiveDate, join: NaiveDate, rules: &RuleSet, taken: Decimal, keep: Decimal) -> Option<(NaiveDate, NaiveDate, i32)> {
    let earned = leave::annual_accrued(rules, join, start, 0).days;
    let days = (earned - taken - keep).floor().min(Decimal::from(30)).to_i32().unwrap_or(0);
    (days >= 5).then(|| (start, start + Days::new(days as u64 - 1), days))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tabular_calendar_is_within_a_day_of_the_announced_one() {
        // 1 Muharram 1446 was announced for 7 July 2024; 1 Shawwal 1447 for 20 March 2026.
        assert_eq!(hijri_to_gregorian(1446, 1, 1), Some(day(2024, 7, 8)));
        assert_eq!(hijri_to_gregorian(1447, 10, 1), Some(day(2026, 3, 20)));
        assert_eq!(hijri_to_gregorian(1447, 12, 10), Some(day(2026, 5, 27)));
    }

    #[test]
    fn forecast_years_have_every_holiday_once() {
        for year in 2028..=2035 {
            let h = holidays(year..=year);
            let count = |name: &str| h.iter().filter(|x| x.name == name).count();
            assert_eq!(count(NEW_YEAR.0), 1, "{year}");
            assert_eq!(count(NATIONAL.0), 2, "{year}");
            assert_eq!(count(ARAFAT.0), 1, "{year}");
            assert_eq!(count(ADHA.0), 3, "{year}");
            assert!((1..=2).contains(&count(HIJRI.0)), "{year}");
            // Two Eids al-Fitr in 2033; in 2035 it falls on National Day, and a day off counts once.
            let fitr = count(FITR.0);
            assert!(if year == 2035 { fitr == 1 } else { (3..=6).contains(&fitr) }, "{year}: {fitr}");
            assert!(h.iter().all(|x| !x.confirmed && x.day.year() == year), "{year}");
            assert!(h.windows(2).all(|w| w[0].day < w[1].day), "{year}");
        }
    }

    /// The plan for every day of three years: each fact of the open month lies before the day the story is written
    /// for, each plan lies ahead all month, and every month the story needs exists.
    #[test]
    fn the_story_holds_on_every_day() {
        let mut d = day(2026, 12, 1);
        while d <= day(2029, 12, 31) {
            let p = Plan::for_day(d);
            let open = p.open;
            assert_eq!(open, Period::of(d));
            let history: Vec<Period> = p.history().collect();
            assert_eq!(history.len(), 14);
            assert_eq!(history[13], open.prev(), "{d}");
            let in_history = |x: NaiveDate| p.first.start() <= x && x < open.start();

            assert!(p.raise_on() > p.first.start() && in_history(p.raise_on()), "{d}");
            let leavers = p.leavers();
            assert!(leavers.iter().all(|(x, _)| in_history(*x)), "{d}");
            assert!(leavers.windows(2).all(|w| w[0].0 < w[1].0), "{d}");
            let (m_from, m_to) = p.maternity();
            assert!(in_history(m_from) && in_history(m_to), "{d}");
            let (adv_month, granted) = p.history_advance();
            assert!(granted < adv_month.start() && in_history(granted), "{d}");
            assert!(history.contains(&p.bounced()) && history.contains(&p.late()), "{d}");

            let [before, now] = p.ahmed_sick();
            assert!(in_history(before.0) && before.1 == open.prev().end() && (before.1 - before.0).num_days() == 14, "{d}");
            assert!(now.0 == open.start() && open.contains(now.1), "{d}");
            // His year of service does not start during the sick leave.
            let join = p.ahmed_join();
            for x in [before.0, now.1] {
                let anniversary = NaiveDate::from_ymd_opt(x.year(), join.month(), join.day()).unwrap();
                assert!(!(before.0 < anniversary && anniversary <= now.1), "{d}: anniversary {anniversary}");
            }

            let k = p.kristine_join();
            assert!(open.contains(k) && k.day() >= 14 && !p.off().contains(&k) && k.weekday().num_days_from_monday() != 4, "{d}");
            assert!(open.contains(p.suresh_last()), "{d}");

            let (h, late) = p.bilal_holiday();
            assert!(p.off().contains(&h) && h < d, "{d}");
            if late {
                assert!(in_history(h), "{d}: the late timesheet needs a locked month");
            } else {
                assert!(open.contains(h), "{d}");
            }
            for (x, ..) in p.bilal_overtime() {
                assert!(open.contains(x) && x < d && !p.off().contains(&x), "{d}");
            }
            for i in 0..16 {
                if let Some(x) = p.site_overtime(i) {
                    assert!(open.contains(x) && x < d, "{d}");
                }
            }
            let absent = p.absences();
            assert!(absent.is_empty() || (absent.len() == 2 && absent[0] < absent[1] && absent[1] < d && open.contains(absent[0])), "{d}");
            let (from, approved) = p.promotion();
            assert!(in_history(from) && open.contains(approved) && approved <= d, "{d}");
            assert!(in_history(p.advance_granted()), "{d}");
            assert!(open.contains(p.requests_made()) && p.requests_made() <= d, "{d}");
            for i in 0..3 {
                let (a, b) = p.team_leave(i);
                assert!(a > open.end() && a < b, "{d}");
            }
            let (a, b) = p.own_leave();
            assert!(a > open.end() && a < b && a.weekday().num_days_from_monday() < 5, "{d}");
            assert_eq!((b - a).num_days() + 1, 4, "{d}");
            for k in 0..3 {
                let (a, b) = p.month_end_leave(k);
                assert!(a >= open.start() + Days::new(18) && a < b && b <= open.end() + Days::new(14), "{d}: {a}");
            }
            for k in 0..2 {
                let (a, b) = p.month_end_request(k);
                assert!(a > d && a < b && a <= open.next().start() + Days::new(14), "{d}: a request waits for days ahead");
            }
            assert!(p.holidays.windows(2).all(|w| w[0].day < w[1].day), "{d}");
            d = d.succ_opt().unwrap();
        }
    }

    /// Someone who joined in 2018 has taken a leave nearly every year: what is left is what was kept in hand plus what
    /// was earned since the last leave, not years of leave.
    #[test]
    fn long_service_does_not_pile_up_leave() {
        let rules = ratib_engine::rules::defaults::all().into_iter().next().unwrap();
        let p = Plan::for_day(day(2026, 12, 22));
        for (i, join, rest) in [(2, day(2018, 6, 10), OFFICE_REST), (6, day(2016, 2, 1), SITE_REST), (30, day(2026, 1, 12), OFFICE_REST)] {
            let leave = p.yearly_leave(i, join, None, rest, &rules, None);
            let settled = join.checked_add_months(Months::new(6)).unwrap();
            assert!(leave.windows(2).all(|w| w[0].1 < w[1].0), "{i}: one after the other");
            for (a, b, days) in &leave {
                assert!(*a >= settled && a <= b && *b < p.open.start() && (5..=30).contains(days), "{i}: {a} {b} {days}");
                assert_eq!((*b - *a).num_days() + 1, i64::from(*days));
            }
            let taken: i32 = leave.iter().map(|l| l.2).sum();
            let left = leave::annual_accrued(&rules, join, p.open.start(), 0).days - Decimal::from(taken);
            assert!(left >= Decimal::ZERO && left <= Decimal::from(50), "{i}: {left} days left");
            if join.year() < 2020 {
                assert!(leave.len() >= 7, "{i}: a leave nearly every year");
            }
            // Days of the story are kept free: a leave that would touch them moves after them, or is left out.
            let story = (p.first.start(), p.open.start());
            assert!(p.yearly_leave(i, join, None, rest, &rules, Some(story)).iter().all(|l| l.1 < story.0), "{i}");
            let story = (day(2026, 5, 4), day(2026, 6, 17));
            let moved = p.yearly_leave(i, join, None, rest, &rules, Some(story));
            assert!(moved.iter().all(|l| l.1 < story.0 || l.0 > story.1), "{i}");
        }
    }
}
