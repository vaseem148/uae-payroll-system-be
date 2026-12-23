//! Leave: how annual leave builds up, and how sick and maternity days are paid.

use crate::{
    explain::Explain,
    money,
    payslip::line_label,
    period::span,
    rules::RuleSet,
    t,
    text::{self, DAYS, MONTHS, Text, count},
};
use chrono::{Datelike, NaiveDate};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum LeaveKind {
    Annual,
    Sick,
    Maternity,
    Parental,
    Bereavement,
    Study,
    Unpaid,
}

impl LeaveKind {
    pub const ALL: [LeaveKind; 7] = [
        LeaveKind::Annual,
        LeaveKind::Sick,
        LeaveKind::Maternity,
        LeaveKind::Parental,
        LeaveKind::Bereavement,
        LeaveKind::Study,
        LeaveKind::Unpaid,
    ];

    pub fn name(self) -> Text {
        match self {
            Self::Annual => t!("Annual leave", "إجازة سنوية"),
            Self::Sick => t!("Sick leave", "إجازة مرضية"),
            Self::Maternity => t!("Maternity leave", "إجازة وضع"),
            Self::Parental => t!("Parental leave", "إجازة والدية"),
            Self::Bereavement => t!("Bereavement leave", "إجازة حداد"),
            Self::Study => t!("Study leave", "إجازة دراسية"),
            Self::Unpaid => t!("Unpaid leave", "إجازة بدون أجر"),
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::Annual => "annual",
            Self::Sick => "sick",
            Self::Maternity => "maternity",
            Self::Parental => "parental",
            Self::Bereavement => "bereavement",
            Self::Study => "study",
            Self::Unpaid => "unpaid",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.code() == code)
    }
}

/// How much of the daily wage a leave day pays.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pay {
    Full,
    Half,
    None,
}

/// Completed calendar months from `from` to `to`: 14 Jan to 13 Feb is 0, to 14 Feb is 1.
pub fn months_between(from: NaiveDate, to: NaiveDate) -> u32 {
    // Month k is complete when the day after `to` has reached the k-th monthly anniversary of `from`.
    let Some(next) = to.succ_opt() else { return 0 };
    if next <= from {
        return 0;
    }
    let estimate = (next.year() - from.year()) * 12 + next.month() as i32 - from.month() as i32;
    let mut months = u32::try_from(estimate.max(0)).unwrap_or(0);
    while months > 0 && from.checked_add_months(chrono::Months::new(months)).is_none_or(|d| d > next) {
        months -= 1;
    }
    months
}

/// The first day of the year of service that `on` lies in: the last anniversary of joining up to `on`. The sick days
/// of Art. 31 are counted per year of service.
pub fn service_year_start(join: NaiveDate, on: NaiveDate) -> NaiveDate {
    let mut years = u32::try_from(on.year() - join.year()).unwrap_or(0);
    loop {
        let start = join.checked_add_months(chrono::Months::new(years * 12)).unwrap_or(join);
        if start <= on || years == 0 {
            return start;
        }
        years -= 1;
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Accrual {
    /// Days of annual leave earned from joining to the date, to 2 decimals.
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = "decimal"))]
    pub days: Decimal,
    pub explain: Explain,
}

/// Annual leave earned from `join` up to and including `as_of`, without days of unpaid leave or absence.
///
/// - Less than 6 months of service: nothing yet.
/// - From 6 months to a year: 2 days for each completed month.
/// - From one year: 30 days a year, for each day of service (30 × days ÷ 365).
pub fn annual_accrued(rules: &RuleSet, join: NaiveDate, as_of: NaiveDate, unpaid_days: u32) -> Accrual {
    let r = &rules.annual_leave;
    let total = span(join, as_of);
    let counted = total.saturating_sub(unpaid_days);
    let year = rules.gratuity.days_per_year.value;
    let counted_days = Explain::days(t!("Days of service counted", "أيام الخدمة المحتسبة"), counted).formula(Text::new(
        format!("{} from {} − {unpaid_days} unpaid", count(total, &DAYS).en, text::date(join).en),
        format!("{} منذ {} − {unpaid_days} بدون أجر", count(total, &DAYS).ar, text::date(join).ar),
    ));
    if Decimal::from(counted) >= year {
        let per_year = r.days_per_year.value;
        let days = money::days(per_year * Decimal::from(counted) / year);
        let explain = Explain::days(t!("Annual leave earned", "الإجازة السنوية المستحقة"), days)
            .formula(Text::new(
                format!("{} × {counted} ÷ {}", money::num(per_year), money::num(year)),
                format!("{} × {counted} ÷ {}", money::num(per_year), money::num(year)),
            ))
            .rule(rules, "annual_leave.days_per_year")
            .input(counted_days);
        return Accrual { days, explain };
    }
    // The first year: by completed months, counted from the day of joining moved on by the unpaid days.
    let effective = as_of - chrono::Days::new(u64::from(unpaid_days));
    let months = months_between(join, effective);
    let months_node = Explain::count(t!("Completed months of service", "أشهر الخدمة المكتملة"), months).input(counted_days);
    if months < r.first_year_min_months.value {
        let explain = Explain::days(t!("Annual leave earned", "الإجازة السنوية المستحقة"), Decimal::ZERO)
            .note(Text::new(
                format!("Leave builds up after {} of service", count(r.first_year_min_months.value, &MONTHS).en),
                format!("تستحق الإجازة بعد {} من الخدمة", count(r.first_year_min_months.value, &MONTHS).ar),
            ))
            .rule(rules, "annual_leave.first_year_min_months")
            .input(months_node);
        return Accrual { days: Decimal::ZERO, explain };
    }
    let per_month = r.first_year_days_per_month.value;
    let days = per_month * Decimal::from(months);
    let explain = Explain::days(t!("Annual leave earned", "الإجازة السنوية المستحقة"), days)
        .formula(Text::new(
            format!("{} × {}", money::num(per_month), count(months, &MONTHS).en),
            format!("{} × {}", money::num(per_month), count(months, &MONTHS).ar),
        ))
        .rule(rules, "annual_leave.first_year_days_per_month")
        .input(months_node);
    Accrual { days, explain }
}

/// The first day whose sickness counts towards the paid days of the year of service that `on` lies in: its first day,
/// or the day after probation, because the entitlement of Art. 31 starts after probation.
pub fn sick_days_count_from(rules: &RuleSet, join: NaiveDate, probation_end: Option<NaiveDate>, on: NaiveDate) -> NaiveDate {
    let year = service_year_start(join, on);
    match probation_end.and_then(|end| end.succ_opt()) {
        Some(settled) if !rules.sick_leave.paid_in_probation.value => year.max(settled),
        _ => year,
    }
}

/// The pay of each sick day of a month, in order. Days 1 to 15 of a year of service are at full pay, 16 to 45 at half
/// pay, then none; the count starts again on the anniversary of joining. A day in probation is not paid and does not
/// use up the paid days. `before`: days counted already in the year of service that `month_start` lies in.
pub fn sick_pay(
    rules: &RuleSet,
    join: NaiveDate,
    probation_end: Option<NaiveDate>,
    month_start: NaiveDate,
    before: u32,
    days: &[NaiveDate],
) -> Vec<Pay> {
    let r = &rules.sick_leave;
    let full = r.full_pay_days.value;
    let half = full + r.half_pay_days.value;
    let counts_from = |on: NaiveDate| sick_days_count_from(rules, join, probation_end, on);
    let mut year = counts_from(month_start);
    let mut used = before;
    days.iter()
        .map(|day| {
            let this_year = counts_from(*day);
            if this_year != year {
                year = this_year;
                used = 0;
            }
            if *day < year {
                return Pay::None;
            }
            used += 1;
            if used <= full {
                Pay::Full
            } else if used <= half {
                Pay::Half
            } else {
                Pay::None
            }
        })
        .collect()
}

/// Maternity days: 45 at full pay, 15 at half pay, then (only with a medical reason) up to 45 unpaid.
pub fn maternity_pay(rules: &RuleSet, before: u32, days: u32) -> Vec<Pay> {
    let r = &rules.maternity;
    let full = r.full_pay_days.value;
    let half = full + r.half_pay_days.value;
    (0..days)
        .map(|i| {
            let n = before + i;
            if n < full {
                Pay::Full
            } else if n < half {
                Pay::Half
            } else {
                Pay::None
            }
        })
        .collect()
}

/// How each kind of leave is paid on a day, apart from the counted bands of sick and maternity leave.
pub fn flat_pay(kind: LeaveKind) -> Pay {
    match kind {
        LeaveKind::Unpaid => Pay::None,
        _ => Pay::Full,
    }
}

/// The value of unused annual leave at the end of service: days × basic ÷ 30.
pub fn encashment(rules: &RuleSet, balance: Decimal, basic: Decimal) -> (Decimal, Explain) {
    let divisor = rules.annual_leave.encashment_divisor.value;
    let daily = money::rate(basic / divisor);
    let days = balance.max(Decimal::ZERO);
    let amount = money::fils(days * daily);
    let explain = Explain::aed(line_label("leave_encashment"), amount)
        .formula(Text::new(
            format!("{} × {}", count(days, &DAYS).en, money::num(daily)),
            format!("{} × {}", count(days, &DAYS).ar, money::num(daily)),
        ))
        .rule(rules, "annual_leave.encashment_divisor")
        .input(Explain::days(t!("Unused days", "الأيام غير المستخدمة"), days))
        .input(
            Explain::aed(t!("Daily basic wage", "الأجر الأساسي اليومي"), daily)
                .formula(Text::new(
                    format!("{} ÷ {}", money::aed(basic), money::num(divisor)),
                    format!("{} ÷ {}", money::aed(basic), money::num(divisor)),
                ))
                .input(Explain::aed(t!("Last basic salary", "آخر راتب أساسي"), basic)),
        );
    (amount, explain)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::defaults;
    use rust_decimal_macros::dec;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn completed_months() {
        assert_eq!(months_between(d(2026, 1, 14), d(2026, 2, 12)), 0);
        assert_eq!(months_between(d(2026, 1, 14), d(2026, 2, 13)), 1);
        assert_eq!(months_between(d(2026, 1, 1), d(2026, 1, 31)), 1);
        assert_eq!(months_between(d(2026, 1, 1), d(2026, 12, 31)), 12);
        assert_eq!(months_between(d(2026, 1, 31), d(2026, 2, 28)), 1);
        assert_eq!(months_between(d(2026, 3, 10), d(2026, 9, 9)), 6);
        assert_eq!(months_between(d(2026, 3, 10), d(2026, 9, 8)), 5);
    }

    #[test]
    fn first_year_and_after() {
        let rules = defaults::uae_2026();
        let join = d(2025, 1, 1);
        // Five months: nothing yet.
        assert_eq!(annual_accrued(&rules, join, d(2025, 5, 31), 0).days, dec!(0));
        // Six completed months: 2 × 6.
        assert_eq!(annual_accrued(&rules, join, d(2025, 6, 30), 0).days, dec!(12));
        // Eleven months: 22 days.
        assert_eq!(annual_accrued(&rules, join, d(2025, 11, 30), 0).days, dec!(22));
        // A full year of 365 days: 30.
        assert_eq!(annual_accrued(&rules, join, d(2025, 12, 31), 0).days, dec!(30));
        // 18 months (546 days): 30 × 546 ÷ 365 = 44.876… → 44.88.
        assert_eq!(annual_accrued(&rules, join, d(2026, 6, 30), 0).days, dec!(44.88));
        // Ten unpaid days push the anniversary back.
        assert_eq!(annual_accrued(&rules, join, d(2025, 12, 31), 10).days, dec!(22));
    }

    #[test]
    fn sick_days_move_through_the_bands() {
        let rules = defaults::uae_2026();
        let december = |days: std::ops::RangeInclusive<u32>| -> Vec<NaiveDate> { days.map(|n| d(2026, 12, n)).collect() };
        let pay = |before, days: Vec<NaiveDate>| sick_pay(&rules, d(2020, 1, 1), None, d(2026, 12, 1), before, &days);
        let ten = pay(10, december(1..=10));
        assert_eq!(ten, [vec![Pay::Full; 5], vec![Pay::Half; 5]].concat());
        assert_eq!(pay(44, december(1..=3)), vec![Pay::Half, Pay::None, Pay::None]);
    }

    #[test]
    fn sick_days_in_probation_do_not_use_up_the_paid_days() {
        let rules = defaults::uae_2026();
        // Joined 15 June, probation to 14 December: sick from the 10th to the 20th.
        let days: Vec<NaiveDate> = (10..=20).map(|n| d(2026, 12, n)).collect();
        let pay = sick_pay(&rules, d(2026, 6, 15), Some(d(2026, 12, 14)), d(2026, 12, 1), 14, &days);
        // Five days in probation without pay, then the fifteenth day at full pay and five at half pay.
        assert_eq!(pay, [vec![Pay::None; 5], vec![Pay::Full; 1], vec![Pay::Half; 5]].concat());
    }

    #[test]
    fn the_sick_days_start_again_with_the_year_of_service() {
        let rules = defaults::uae_2026();
        let days: Vec<NaiveDate> = (8..=12).map(|n| d(2026, 12, n)).collect();
        // Joined on 10 December 2020: the year of service turns on 10 December 2026.
        let pay = sick_pay(&rules, d(2020, 12, 10), None, d(2026, 12, 1), 44, &days);
        assert_eq!(pay, vec![Pay::Half, Pay::None, Pay::Full, Pay::Full, Pay::Full]);
        assert_eq!(service_year_start(d(2020, 12, 10), d(2026, 12, 9)), d(2025, 12, 10));
        assert_eq!(service_year_start(d(2020, 12, 10), d(2026, 12, 10)), d(2026, 12, 10));
        assert_eq!(service_year_start(d(2024, 2, 29), d(2025, 2, 28)), d(2025, 2, 28));
        assert_eq!(service_year_start(d(2024, 2, 29), d(2024, 5, 1)), d(2024, 2, 29));
    }

    #[test]
    fn maternity_bands() {
        let rules = defaults::uae_2026();
        let pay = maternity_pay(&rules, 40, 25);
        assert_eq!(pay.iter().filter(|p| **p == Pay::Full).count(), 5);
        assert_eq!(pay.iter().filter(|p| **p == Pay::Half).count(), 15);
        assert_eq!(pay.iter().filter(|p| **p == Pay::None).count(), 5);
    }

    #[test]
    fn unused_leave_is_paid_on_the_basic_wage() {
        let rules = defaults::uae_2026();
        // 12.5 days × (9,000 ÷ 30 = 300) = 3,750.00
        let (amount, explain) = encashment(&rules, dec!(12.5), dec!(9000));
        assert_eq!(amount, dec!(3750.00));
        assert_eq!(explain.inputs[1].value, dec!(300));
        assert_eq!(encashment(&rules, dec!(-3), dec!(9000)).0, dec!(0));
    }
}
