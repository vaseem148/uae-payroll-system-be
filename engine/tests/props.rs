//! Properties that hold for any input, checked with random inputs (proptest).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use chrono::{Days, NaiveDate};
use proptest::prelude::*;
use ratib_engine::{
    Period,
    gratuity::{GratuityInput, gratuity},
    ids,
    leave::{LeaveKind, annual_accrued},
    payslip::{Advance, Category, Contract, Item, LeaveSpan, PayInput, Section, TimeEntry, TimeKind, calculate},
    rules::{DayBasis, defaults},
    sif::{self, Employer, Record},
    t,
};
use rust_decimal::Decimal;

fn date(offset: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2010, 1, 1).unwrap() + Days::new(u64::from(offset))
}

/// An amount in fils between 0 and `max` AED.
fn money(max: i64) -> impl Strategy<Value = Decimal> {
    (0..=max * 100).prop_map(|f| Decimal::new(f, 2))
}

fn contract(basic: Decimal, housing: Decimal, transport: Decimal, other: Decimal) -> Contract {
    Contract {
        effective_from: date(0),
        effective_to: None,
        basic,
        housing,
        transport,
        other,
        rest_days: vec![5, 6],
        air_ticket_annual: Decimal::ZERO,
    }
}

fn item(id: &str, category: Category, amount: Decimal) -> Item {
    Item { id: id.into(), category, label: t!("Item", "بند"), amount, recurring: false, held_back: Decimal::ZERO }
}

fn plain(period: Period, contracts: Vec<Contract>) -> PayInput {
    PayInput {
        period,
        join_date: date(0),
        last_day: None,
        probation_end: None,
        uae_national: false,
        pension_scheme: None,
        pension_salary: None,
        contracts,
        time: vec![],
        leave: vec![],
        sick_days_before: 0,
        maternity_days_before: 0,
        holidays: vec![],
        items: vec![],
        advances: vec![],
        retro: vec![],
        exit: None,
        previous: None,
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 400, ..ProptestConfig::default() })]

    /// More service never means less gratuity, and the cap of 24 months' basic always holds.
    #[test]
    fn gratuity_grows_with_service_and_stays_under_the_cap(
        join in 0u32..3000,
        first in 0u32..12000,
        more in 0u32..4000,
        unpaid in 0u32..200,
        basic in money(150_000),
    ) {
        let rules = defaults::uae_2026();
        let at = |days: u32| gratuity(&rules, &GratuityInput {
            join_date: date(join),
            last_day: date(join + days),
            last_basic: basic,
            unpaid_days: unpaid,
            uae_national: false,
        });
        let early = at(first);
        let late = at(first + more);
        prop_assert!(early.amount <= late.amount, "{} > {}", early.amount, late.amount);
        prop_assert!(late.amount <= basic * Decimal::from(24));
        prop_assert!(early.amount >= Decimal::ZERO);
        prop_assert_eq!(early.amount.scale() <= 2, true);
        if early.counted_days < 365 {
            prop_assert_eq!(early.amount, Decimal::ZERO);
        }
        prop_assert_eq!(late.explain.value, late.amount);
    }

    /// A UAE national never gets an Art. 51 gratuity.
    #[test]
    fn nationals_get_no_gratuity(days in 0u32..15000, basic in money(80_000)) {
        let rules = defaults::uae_2026();
        let g = gratuity(&rules, &GratuityInput {
            join_date: date(0), last_day: date(days), last_basic: basic, unpaid_days: 0, uae_national: true,
        });
        prop_assert_eq!(g.amount, Decimal::ZERO);
    }

    /// Part months: never more than the monthly amount, exactly the monthly amount for a full month, and more days
    /// employed never pay less. On every day basis.
    #[test]
    fn pro_rata_is_bounded_exact_and_monotonic(
        basic in money(60_000),
        housing in money(25_000),
        start in 1u32..=28,
        length in 0u32..=30,
        extra in 0u32..=5,
        month in 1u32..=12,
        basis in prop_oneof![Just(DayBasis::CalendarDays), Just(DayBasis::Fixed30), Just(DayBasis::WorkingDays)],
    ) {
        let mut rules = defaults::uae_2026();
        rules.policy.day_basis.value = basis;
        let period = Period::new(2027, month).unwrap();
        let c = contract(basic, housing, Decimal::ZERO, Decimal::ZERO);
        let full = calculate(&rules, &plain(period, vec![c.clone()]));
        let basic_of = |p: &ratib_engine::payslip::Payslip| -> Decimal {
            p.lines.iter().filter(|l| l.code == "basic").map(|l| l.amount).sum()
        };
        prop_assert_eq!(basic_of(&full), basic);
        let first = (start).min(period.days());
        let join = NaiveDate::from_ymd_opt(2027, month, first).unwrap();
        let shorter_end = (join + Days::new(u64::from(length))).min(period.end());
        let longer_end = (shorter_end + Days::new(u64::from(extra))).min(period.end());
        let mut short = plain(period, vec![c.clone()]);
        short.join_date = join;
        short.last_day = Some(shorter_end);
        let mut long = short.clone();
        long.last_day = Some(longer_end);
        let (a, b) = (calculate(&rules, &short), calculate(&rules, &long));
        prop_assert!(basic_of(&a) <= basic_of(&b), "{} > {}", basic_of(&a), basic_of(&b));
        prop_assert!(basic_of(&b) <= basic);
        prop_assert!(a.gross <= full.gross);
    }

    /// Whatever goes in, net pay is exactly the sum of the rounded lines, every line is in fils, and the WPS split
    /// (fixed + variable) is net pay.
    #[test]
    fn lines_always_add_up_to_net_pay(
        basic in money(40_000),
        housing in money(15_000),
        transport in money(3_000),
        other in money(2_000),
        overtime in proptest::collection::vec((1u32..=28, 1u32..=16, 0usize..4), 0..6),
        absent in proptest::collection::vec(1u32..=28, 0..4),
        sick in (0u32..60, 1u32..=20, 0u32..10),
        bonus in money(5_000),
        fine in money(1_000),
        advance in (money(20_000), money(3_000)),
        national in any::<bool>(),
        join in 1u32..=28,
    ) {
        let rules = defaults::uae_2026();
        let period = Period::new(2026, 12).unwrap();
        let mut i = plain(period, vec![contract(basic, housing, transport, other)]);
        if join > 14 {
            i.join_date = NaiveDate::from_ymd_opt(2026, 12, join).unwrap();
        }
        let kinds = [TimeKind::Overtime, TimeKind::NightOvertime, TimeKind::RestDay, TimeKind::PublicHoliday];
        i.time = overtime
            .iter()
            .map(|(day, quarters, kind)| TimeEntry {
                date: NaiveDate::from_ymd_opt(2026, 12, *day).unwrap(),
                kind: kinds[*kind],
                hours: Decimal::new(i64::from(*quarters) * 25, 2),
            })
            .chain(absent.iter().map(|day| TimeEntry {
                date: NaiveDate::from_ymd_opt(2026, 12, *day).unwrap(),
                kind: TimeKind::UnpaidAbsence,
                hours: Decimal::ZERO,
            }))
            .collect();
        let (before, from, length) = sick;
        i.sick_days_before = before;
        i.leave = vec![LeaveSpan {
            kind: LeaveKind::Sick,
            from: NaiveDate::from_ymd_opt(2026, 12, from).unwrap(),
            to: NaiveDate::from_ymd_opt(2026, 12, (from + length).min(31)).unwrap(),
        }];
        i.items = vec![
            item("b", Category::Bonus, bonus),
            item("f", Category::Fine, fine),
        ];
        i.advances = vec![Advance { id: "a".into(), label: t!("Advance", "سلفة"), outstanding: advance.0, instalment: advance.1 }];
        if national {
            i.uae_national = true;
            i.pension_scheme = Some("gpssa_2023".into());
        }
        let p = calculate(&rules, &i);
        let earned: Decimal = p.lines.iter().filter(|l| l.section == Section::Earning).map(|l| l.amount).sum();
        let deducted: Decimal = p.lines.iter().filter(|l| l.section == Section::Deduction).map(|l| l.amount).sum();
        prop_assert_eq!(p.gross, earned);
        prop_assert_eq!(p.deductions, deducted);
        prop_assert_eq!(p.net, earned - deducted);
        for l in &p.lines {
            prop_assert!(l.amount.scale() <= 2, "{} = {}", l.code, l.amount);
            prop_assert_eq!(l.amount, l.explain.value);
        }
        prop_assert!(p.net >= Decimal::ZERO);
        prop_assert_eq!(p.fixed + p.variable, p.net);
        prop_assert!(p.fixed >= Decimal::ZERO && p.variable >= Decimal::ZERO);
        // The same input gives the same payslip.
        prop_assert_eq!(&calculate(&rules, &i), &p);
    }

    /// Deductions never take more than their caps: 50% in all, 20% for advances, 5% for fines. What is held back
    /// is carried, never lost.
    #[test]
    fn deductions_stay_within_the_caps(
        basic in money(30_000),
        housing in money(10_000),
        fine in money(5_000),
        overpayment in money(20_000),
        court in money(20_000),
        damage in money(5_000),
        advance in (money(50_000), money(20_000)),
    ) {
        let rules = defaults::uae_2026();
        let mut i = plain(Period::new(2026, 12).unwrap(), vec![contract(basic, housing, Decimal::ZERO, Decimal::ZERO)]);

        i.items = vec![
            item("f", Category::Fine, fine),
            item("o", Category::Overpayment, overpayment),
            item("c", Category::CourtDebt, court),
            item("d", Category::Damage, damage),
        ];
        i.advances = vec![Advance { id: "a".into(), label: t!("Advance", "سلفة"), outstanding: advance.0, instalment: advance.1 }];
        let p = calculate(&rules, &i);
        let wage = basic + housing;
        let take = |code: &str| -> Decimal { p.lines.iter().filter(|l| l.code == code).map(|l| l.amount).sum() };
        let half = ratib_engine::fils(wage / Decimal::from(2));
        prop_assert!(p.deductions <= half, "{} > {}", p.deductions, half);
        prop_assert!(take("advance") <= ratib_engine::fils(wage * Decimal::new(2, 1)));
        prop_assert!(take("fine") <= ratib_engine::fils(wage * Decimal::new(5, 2)));
        prop_assert!(take("overpayment") <= ratib_engine::fils(wage * Decimal::new(2, 1)));
        prop_assert!(take("court_debt") <= ratib_engine::fils(wage * Decimal::new(25, 2)));
        for l in p.lines.iter().filter(|l| l.section == Section::Deduction) {
            prop_assert!(l.amount >= Decimal::ZERO && l.carried >= Decimal::ZERO);
            let asked = match l.code.as_str() {
                "fine" => fine,
                "overpayment" => overpayment,
                "court_debt" => court,
                "damage" => damage,
                "advance" => advance.1.min(advance.0),
                _ => continue,
            };
            prop_assert_eq!(l.amount + l.carried, ratib_engine::fils(asked));
        }
    }

    /// Annual leave builds up and never goes back, is nothing in the first six months, and is never more than
    /// 30 days per 365 days of service.
    #[test]
    fn leave_accrual_only_grows_and_has_a_ceiling(join in 0u32..3000, a in 0u32..4000, b in 0u32..400, unpaid in 0u32..60) {
        let rules = defaults::uae_2026();
        let early = annual_accrued(&rules, date(join), date(join + a), unpaid);
        let late = annual_accrued(&rules, date(join), date(join + a + b), unpaid);
        prop_assert!(early.days <= late.days);
        let service = Decimal::from((a + b + 1).saturating_sub(unpaid));
        let ceiling = Decimal::from(30) * service / Decimal::from(365) + Decimal::new(1, 2);
        prop_assert!(late.days <= ceiling, "{} > {}", late.days, ceiling);
        if a + 1 < 150 {
            prop_assert_eq!(early.days, Decimal::ZERO);
        }
    }

    /// Any file the builder writes passes the validator.
    #[test]
    fn built_salary_files_validate(
        rows in proptest::collection::vec((0u64..99_999_999, money(50_000), money(9_000), 1u32..=28, 0u32..5), 1..30),
        hour in 0u32..24,
    ) {
        let employer = Employer { establishment_id: "0000001234567".into(), routing_code: "807100101".into(), reference: "Test".into() };
        let period = Period::new(2026, 12).unwrap();
        let records: Vec<Record> = rows.iter().enumerate().map(|(n, (account, fixed, variable, start, unpaid))| Record {
            person_id: format!("1002{:010}", n),
            routing_code: "807200202".into(),
            iban: ids::iban_ae("072", &format!("{account:016}")).unwrap(),
            from: NaiveDate::from_ymd_opt(2026, 12, *start).unwrap(),
            to: period.end(),
            fixed: *fixed,
            variable: *variable,
            unpaid_days: *unpaid,
            evp: ratib_engine::payslip::Evp { other: *variable, ..Default::default() },
        }).collect();
        let created = NaiveDate::from_ymd_opt(2026, 12, 28).unwrap().and_hms_opt(hour, 5, 9).unwrap();
        let file = sif::build(&employer, created, period, &records);
        prop_assert_eq!(sif::validate(&file.file_name, &file.content), vec![]);
        let sum: Decimal = records.iter().map(|r| r.fixed + r.variable).sum();
        prop_assert_eq!(file.total, sum);
    }

    /// Every IBAN made for an account number is valid, and changing one digit makes it invalid.
    #[test]
    fn iban_check_digits_catch_single_errors(account in 0u64..9_999_999_999_999_999, position in 4usize..23, bump in 1u8..10) {
        let iban = ids::iban_ae("071", &format!("{account:016}")).unwrap();
        prop_assert!(ids::iban_valid(&iban));
        let mut bytes = iban.into_bytes();
        bytes[position] = b'0' + (bytes[position] - b'0' + bump) % 10;
        prop_assert!(!ids::iban_valid(std::str::from_utf8(&bytes).unwrap()));
    }
}
