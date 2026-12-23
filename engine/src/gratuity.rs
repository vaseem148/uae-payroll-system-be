//! End-of-service gratuity, Federal Decree-Law No. 33 of 2021, Art. 51.
//!
//! 21 days of the last basic wage for each of the first five years, 30 days for each year after; part years pro rata
//! once a year of continuous service is complete; unpaid absence does not count as service; the total is capped.

use crate::{
    explain::Explain,
    money,
    payslip::line_label,
    period::span,
    rules::RuleSet,
    t,
    text::{DAYS, MONTHS, Text, YEARS, count},
};
use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GratuityInput {
    pub join_date: NaiveDate,
    /// The last day of employment.
    pub last_day: NaiveDate,
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = "decimal"))]
    pub last_basic: Decimal,
    /// Days of unpaid absence or unpaid leave during the whole service.
    pub unpaid_days: u32,
    pub uae_national: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Gratuity {
    pub eligible: bool,
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = "decimal"))]
    pub amount: Decimal,
    pub service_days: u32,
    pub counted_days: u32,
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = "decimal"))]
    pub years: Decimal,
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = "decimal"))]
    pub days_owed: Decimal,
    pub capped: bool,
    pub explain: Explain,
}

pub fn gratuity(rules: &RuleSet, input: &GratuityInput) -> Gratuity {
    let g = &rules.gratuity;
    let service_days = span(input.join_date, input.last_day);
    let counted_days = service_days.saturating_sub(input.unpaid_days);
    let per_year = g.days_per_year.value;
    let years = Decimal::from(counted_days) / per_year;
    let shown_years = years.round_dp(4);
    let basic = input.last_basic;

    let service = Explain::new(t!("Years of service counted", "سنوات الخدمة المحتسبة"), shown_years, crate::Unit::Years)
        .formula(Text::new(
            format!("({} − {} unpaid) ÷ {}", count(service_days, &DAYS).en, input.unpaid_days, money::num(per_year)),
            format!("({} − {} بدون أجر) ÷ {}", count(service_days, &DAYS).ar, input.unpaid_days, money::num(per_year)),
        ))
        .rule(rules, "gratuity.days_per_year")
        .input(Explain::on(t!("Joined", "تاريخ الالتحاق"), input.join_date))
        .input(Explain::on(t!("Last day", "آخر يوم عمل"), input.last_day))
        .input(Explain::days(t!("Unpaid days, not counted", "أيام بدون أجر، غير محتسبة"), input.unpaid_days));

    let label = line_label("gratuity");
    if input.uae_national && g.nationals_excluded.value {
        let explain = Explain::aed(label, Decimal::ZERO)
            .note(t!(
                "UAE nationals are covered by the pension law instead of a gratuity.",
                "يخضع المواطنون لقانون المعاشات بدلًا من مكافأة نهاية الخدمة."
            ))
            .rule(rules, "gratuity.nationals_excluded")
            .input(service);
        return Gratuity {
            eligible: false,
            amount: Decimal::ZERO,
            service_days,
            counted_days,
            years: shown_years,
            days_owed: Decimal::ZERO,
            capped: false,
            explain,
        };
    }
    if counted_days < g.min_service_days.value {
        let explain = Explain::aed(label, Decimal::ZERO)
            .note(Text::new(
                format!("Needs {} of continuous service; counted {counted_days}.", count(g.min_service_days.value, &DAYS).en),
                format!("تُستحق بعد {} من الخدمة المتصلة؛ المحتسب {counted_days}.", count(g.min_service_days.value, &DAYS).ar),
            ))
            .rule(rules, "gratuity.min_service_days")
            .input(service);
        return Gratuity {
            eligible: false,
            amount: Decimal::ZERO,
            service_days,
            counted_days,
            years: shown_years,
            days_owed: Decimal::ZERO,
            capped: false,
            explain,
        };
    }

    let band = g.first_band_years.value;
    let first_years = years.min(band);
    let later_years = (years - band).max(Decimal::ZERO);
    let first = first_years * g.days_first_band.value;
    let later = later_years * g.days_after.value;
    let days_owed = (first + later).round_dp(4);
    let divisor = g.daily_divisor.value;
    let daily = money::rate(divisor.daily(basic));
    let uncapped = money::fils(days_owed * daily);
    let cap = money::fils(basic * g.cap_months_basic.value);
    let capped = uncapped > cap;
    let amount = uncapped.min(cap);

    let (div_en, div_ar) = divisor.formula();
    let daily_node = Explain::aed(t!("Daily basic wage", "الأجر الأساسي اليومي"), daily)
        .formula(Text::new(format!("{} {div_en}", money::aed(basic)), format!("{} {div_ar}", money::aed(basic))))
        .rule(rules, "gratuity.daily_divisor")
        .input(Explain::aed(t!("Last basic salary", "آخر راتب أساسي"), basic).rule(rules, "gratuity.days_first_band"));
    let first_node = Explain::days(t!("Days for the first five years", "أيام السنوات الخمس الأولى"), first.round_dp(4))
        .formula(Text::new(
            format!("{} × {}", count(first_years.round_dp(4), &YEARS).en, money::num(g.days_first_band.value)),
            format!("{} × {}", count(first_years.round_dp(4), &YEARS).ar, money::num(g.days_first_band.value)),
        ))
        .rule(rules, "gratuity.days_first_band");
    let later_node = Explain::days(t!("Days for the years after five", "أيام السنوات بعد الخامسة"), later.round_dp(4))
        .formula(Text::new(
            format!("{} × {}", count(later_years.round_dp(4), &YEARS).en, money::num(g.days_after.value)),
            format!("{} × {}", count(later_years.round_dp(4), &YEARS).ar, money::num(g.days_after.value)),
        ))
        .rule(rules, "gratuity.days_after");
    let days_node = Explain::days(t!("Days of basic wage owed", "أيام الأجر الأساسي المستحقة"), days_owed)
        .formula(Text::new(
            format!("{} + {}", money::num(first.round_dp(4)), money::num(later.round_dp(4))),
            format!("{} + {}", money::num(first.round_dp(4)), money::num(later.round_dp(4))),
        ))
        .input(service)
        .input(first_node)
        .input(later_node);
    let mut explain = Explain::aed(label, amount)
        .formula(Text::new(
            format!("{} × {}", count(days_owed, &DAYS).en, money::num(daily)),
            format!("{} × {}", count(days_owed, &DAYS).ar, money::num(daily)),
        ))
        .rule(rules, "gratuity.days_first_band")
        .input(days_node)
        .input(daily_node);
    let cap_node = Explain::aed(t!("Cap: two years' wage", "الحد الأقصى: أجر سنتين"), cap)
        .formula(Text::new(
            format!("{} × {}", money::aed(basic), money::num(g.cap_months_basic.value)),
            format!("{} × {}", money::aed(basic), money::num(g.cap_months_basic.value)),
        ))
        .rule(rules, "gratuity.cap_months_basic");
    explain = explain.input(cap_node);
    if capped {
        explain = explain.note(Text::new(
            format!("{} is more than the cap, so the cap is paid.", money::aed(uncapped)),
            format!("{} أكثر من الحد الأقصى، لذا يُدفع الحد الأقصى.", money::aed(uncapped)),
        ));
    }
    Gratuity { eligible: true, amount, service_days, counted_days, years: shown_years, days_owed, capped, explain }
}

/// "6 years, 2 months" for the screen; years are counted days ÷ 365.
pub fn describe_service(join: NaiveDate, last_day: NaiveDate) -> Text {
    let months = crate::leave::months_between(join, last_day);
    let (years, months) = match (months / 12, months % 12) {
        (0, months) => return count(months, &MONTHS),
        (years, 0) => return count(years, &YEARS),
        (years, months) => (count(years, &YEARS), count(months, &MONTHS)),
    };
    Text::new(format!("{}, {}", years.en, months.en), format!("{} و{}", years.ar, months.ar))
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
    fn less_than_a_year_gets_nothing() {
        let rules = defaults::uae_2026();
        let g = gratuity(
            &rules,
            &GratuityInput {
                join_date: d(2026, 1, 1),
                last_day: d(2026, 12, 30),
                last_basic: dec!(8000),
                unpaid_days: 0,
                uae_national: false,
            },
        );
        assert!(!g.eligible);
        assert_eq!(g.amount, dec!(0));
    }

    #[test]
    fn the_cap_binds_after_a_long_service() {
        let rules = defaults::uae_2026();
        // 30 years: 5 × 21 + 25 × 30 = 855 days × 333.3333 = 285,000.0 > 24 × 10,000 = 240,000.
        let g = gratuity(
            &rules,
            &GratuityInput {
                join_date: d(1996, 1, 1),
                last_day: d(2025, 12, 23),
                last_basic: dec!(10000),
                unpaid_days: 0,
                uae_national: false,
            },
        );
        assert!(g.capped);
        assert_eq!(g.amount, dec!(240000.00));
    }
}
