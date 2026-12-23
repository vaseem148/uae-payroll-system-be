//! Worked examples. Each number is worked out by hand in the comment above its assertion, the way a payroll
//! officer would check a payslip with a calculator.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use chrono::NaiveDate;
use ratib_engine::{
    Period,
    leave::LeaveKind,
    payslip::{
        Advance, Category, Contract, Exit, Holiday, Item, LeaveSpan, PayInput, Payslip, Previous, PreviousLine, Retro, Section, Severity,
        TimeEntry, TimeKind, calculate,
    },
    rules::{DayBasis, RuleSet, defaults},
    t,
};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

fn d(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).unwrap()
}

fn rules() -> RuleSet {
    defaults::uae_2026()
}

fn contract(basic: Decimal, housing: Decimal, transport: Decimal) -> Contract {
    Contract {
        effective_from: d(2020, 1, 1),
        effective_to: None,
        basic,
        housing,
        transport,
        other: dec!(0),
        rest_days: vec![6],
        air_ticket_annual: dec!(0),
    }
}

fn input(period: (i32, u32), contracts: Vec<Contract>) -> PayInput {
    PayInput {
        period: Period::new(period.0, period.1).unwrap(),
        join_date: d(2020, 1, 1),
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

fn line(p: &Payslip, code: &str) -> Decimal {
    p.lines.iter().filter(|l| l.code == code).map(|l| l.amount).sum()
}

fn has(p: &Payslip, code: &str) -> bool {
    p.issues.iter().any(|i| i.code == code)
}

/// The invariant every payslip keeps: net is the sum of its lines, and the WPS split adds up to net.
fn adds_up(p: &Payslip) {
    let earned: Decimal = p.lines.iter().filter(|l| l.section == Section::Earning).map(|l| l.amount).sum();
    let deducted: Decimal = p.lines.iter().filter(|l| l.section == Section::Deduction).map(|l| l.amount).sum();
    assert_eq!(p.gross, earned);
    assert_eq!(p.deductions, deducted);
    assert_eq!(p.net, earned - deducted);
    assert_eq!(p.fixed + p.variable, p.net);
    for l in &p.lines {
        assert!(l.amount.scale() <= 2, "{} has {}", l.code, l.amount);
        assert_eq!(l.amount, l.explain.value, "{}: the explanation shows another number", l.code);
    }
}

#[test]
fn a_full_month_pays_the_contract_exactly() {
    // 10,000 basic + 4,000 housing + 1,000 transport, all of December: no division at all.
    let p = calculate(&rules(), &input((2026, 12), vec![contract(dec!(10000), dec!(4000), dec!(1000))]));
    adds_up(&p);
    assert_eq!(line(&p, "basic"), dec!(10000.00));
    assert_eq!(line(&p, "housing"), dec!(4000.00));
    assert_eq!(line(&p, "transport"), dec!(1000.00));
    assert_eq!(p.net, dec!(15000.00));
    assert_eq!(p.days.employed, 31);
    assert!(p.issues.is_empty(), "{:?}", p.issues);
}

#[test]
fn a_joiner_is_paid_for_the_days_from_joining() {
    // Joined on 14 December: 14 to 31 December is 18 of 31 days.
    let mut i = input((2026, 12), vec![contract(dec!(9000), dec!(3000), dec!(800))]);
    i.join_date = d(2026, 12, 14);
    i.contracts[0].effective_from = d(2026, 12, 14);
    let p = calculate(&rules(), &i);
    adds_up(&p);
    // 9,000 × 18 ÷ 31 = 5,225.8064… → 5,225.81
    assert_eq!(line(&p, "basic"), dec!(5225.81));
    // 3,000 × 18 ÷ 31 = 1,741.9354… → 1,741.94
    assert_eq!(line(&p, "housing"), dec!(1741.94));
    // 800 × 18 ÷ 31 = 464.5161… → 464.52
    assert_eq!(line(&p, "transport"), dec!(464.52));
    // 5,225.81 + 1,741.94 + 464.52
    assert_eq!(p.net, dec!(7432.27));
    assert!(has(&p, "JOINER"));
    let basic = p.lines.iter().find(|l| l.code == "basic").unwrap();
    assert_eq!(basic.explain.formula.as_ref().unwrap().en, "9,000.00 × 18 ÷ 31");
}

#[test]
fn overtime_rest_days_and_public_holidays_have_their_premiums() {
    // Hourly basic wage: 6,000 ÷ 30 ÷ 8 = 25.0000. Hourly wage with allowances: 8,000 ÷ 30 ÷ 8 = 33.3333.
    let mut i = input((2026, 12), vec![contract(dec!(6000), dec!(1500), dec!(500))]);
    i.holidays = vec![Holiday { date: d(2026, 12, 2), name: t!("UAE National Day", "عيد الاتحاد") }];
    i.time = vec![
        TimeEntry { date: d(2026, 12, 9), kind: TimeKind::Overtime, hours: dec!(2) },
        TimeEntry { date: d(2026, 12, 10), kind: TimeKind::NightOvertime, hours: dec!(2) },
        TimeEntry { date: d(2026, 12, 2), kind: TimeKind::PublicHoliday, hours: dec!(8) },
        // 6 December 2026 is a Sunday, the rest day in the contract.
        TimeEntry { date: d(2026, 12, 6), kind: TimeKind::RestDay, hours: dec!(4) },
    ];
    let p = calculate(&rules(), &i);
    adds_up(&p);
    // 2 h × 25 × 125% = 62.50 (Art. 19(2))
    assert_eq!(line(&p, "overtime"), dec!(62.50));
    // 2 h × 25 × 150% = 75.00 (Art. 19(3))
    assert_eq!(line(&p, "overtime_night"), dec!(75.00));
    // Art. 28(2): the normal wage of the hours, plus 50% of the basic wage.
    // 8 h × (33.3333 + 25 × 50%) = 366.6664 → 366.67
    assert_eq!(line(&p, "public_holiday_work"), dec!(366.67));
    // Art. 19(4), the same way: 4 h × (33.3333 + 12.50) = 183.3332 → 183.33
    assert_eq!(line(&p, "rest_day_work"), dec!(183.33));
    // 6,000 + 1,500 + 500 + 62.50 + 75 + 366.67 + 183.33
    assert_eq!(p.gross, dec!(8687.50));
    // Overtime is the variable part of the WPS record.
    assert_eq!(p.evp.overtime, dec!(687.50));
    assert_eq!(p.fixed, dec!(8000.00));
    let holiday = p.lines.iter().find(|l| l.code == "public_holiday_work").unwrap();
    assert_eq!(holiday.explain.inputs[0].label.en, "2 Dec 2026, UAE National Day");
    assert_eq!(holiday.explain.inputs[0].rule.as_ref().unwrap().path, "overtime.holiday_premium");
    assert_eq!(holiday.explain.inputs[0].formula.as_ref().unwrap().en, "8 hours × (33.3333 + 25 × 50%)");
    assert!(p.issues.is_empty(), "{:?}", p.issues);
}

#[test]
fn hours_that_do_not_fit_their_day_are_warnings() {
    let mut i = input((2026, 12), vec![contract(dec!(6000), dec!(0), dec!(0))]);
    i.holidays = vec![Holiday { date: d(2026, 12, 2), name: t!("National Day", "عيد الاتحاد") }];
    let entry = |day, kind| TimeEntry { date: d(2026, 12, day), kind, hours: dec!(1) };
    // 6 and 13 December 2026 are Sundays, the rest day.
    i.time = vec![entry(2, TimeKind::NightOvertime), entry(6, TimeKind::Overtime), entry(9, TimeKind::RestDay)];
    let p = calculate(&rules(), &i);
    assert_eq!(p.issues.iter().filter(|i| i.code == "OVERTIME_ON_DAY_OFF").count(), 2);
    assert!(has(&p, "NOT_A_REST_DAY"));
    i.holidays.push(Holiday { date: d(2026, 12, 13), name: t!("Mourning", "حداد") });
    i.time = vec![entry(13, TimeKind::RestDay), entry(13, TimeKind::PublicHoliday), entry(16, TimeKind::Overtime)];
    i.leave = vec![LeaveSpan { kind: LeaveKind::Annual, from: d(2026, 12, 16), to: d(2026, 12, 16) }];
    let p = calculate(&rules(), &i);
    assert_eq!(p.issues.iter().filter(|i| i.code == "DAY_OFF_TWICE").count(), 1);
    assert_eq!(p.issues.iter().filter(|i| i.code == "HOURS_ON_LEAVE").count(), 1);
}

#[test]
fn more_than_two_overtime_hours_a_day_is_a_warning() {
    let mut i = input((2026, 12), vec![contract(dec!(6000), dec!(0), dec!(0))]);
    i.time = vec![TimeEntry { date: d(2026, 12, 9), kind: TimeKind::Overtime, hours: dec!(3.5) }];
    let p = calculate(&rules(), &i);
    assert!(has(&p, "OVERTIME_LIMIT"));
    // Still paid: 3.5 h × 25 × 125% = 109.375 → 109.38
    assert_eq!(line(&p, "overtime"), dec!(109.38));
}

#[test]
fn sick_leave_moves_from_full_to_half_pay() {
    // 10 sick days already this year; 1 to 10 December are days 11 to 20:
    // days 11 to 15 (1 to 5 Dec) full pay, days 16 to 20 (6 to 10 Dec) half pay.
    let mut i = input((2026, 12), vec![contract(dec!(8000), dec!(2500), dec!(500))]);
    i.sick_days_before = 10;
    i.leave = vec![LeaveSpan { kind: LeaveKind::Sick, from: d(2026, 12, 1), to: d(2026, 12, 10) }];
    let p = calculate(&rules(), &i);
    adds_up(&p);
    // Daily wage 11,000 ÷ 31 = 354.8387; 5 days × 354.8387 × 50% = 887.09675 → 887.10
    assert_eq!(line(&p, "sick_half_pay"), dec!(-887.10));
    assert_eq!(p.days.half_pay, 5);
    // 11,000 − 887.10
    assert_eq!(p.net, dec!(10112.90));
}

#[test]
fn sick_leave_in_probation_is_unpaid() {
    let mut i = input((2026, 12), vec![contract(dec!(6200), dec!(0), dec!(0))]);
    i.probation_end = d(2027, 2, 28).into();
    i.leave = vec![LeaveSpan { kind: LeaveKind::Sick, from: d(2026, 12, 7), to: d(2026, 12, 8) }];
    let p = calculate(&rules(), &i);
    // 6,200 ÷ 31 = 200.0000 a day; 2 days without pay = 400.00
    assert_eq!(line(&p, "sick_unpaid"), dec!(-400.00));
    let sick = p.lines.iter().find(|l| l.code == "sick_unpaid").unwrap();
    assert_eq!(sick.explain.rule.as_ref().unwrap().path, "sick_leave.paid_in_probation");
}

#[test]
fn a_whole_february_without_pay_pays_nothing_on_a_fixed_thirty_day_basis() {
    let mut rules = rules();
    rules.policy.day_basis.value = DayBasis::Fixed30;
    let mut i = input((2027, 2), vec![contract(dec!(9000), dec!(0), dec!(0))]);
    i.leave = vec![LeaveSpan { kind: LeaveKind::Unpaid, from: d(2027, 2, 1), to: d(2027, 2, 28) }];
    let p = calculate(&rules, &i);
    adds_up(&p);
    // Paid 30 days, away the whole month: 30 days × 300 come off, not 28.
    assert_eq!(line(&p, "unpaid_leave"), dec!(-9000.00));
    assert_eq!(p.net, dec!(0));
}

#[test]
fn unpaid_absence_takes_the_daily_wage() {
    let mut i = input((2026, 12), vec![contract(dec!(8000), dec!(2500), dec!(500))]);
    i.time = vec![
        TimeEntry { date: d(2026, 12, 15), kind: TimeKind::UnpaidAbsence, hours: dec!(0) },
        TimeEntry { date: d(2026, 12, 16), kind: TimeKind::UnpaidAbsence, hours: dec!(0) },
    ];
    let p = calculate(&rules(), &i);
    adds_up(&p);
    // 2 days × (11,000 ÷ 31 = 354.8387) = 709.6774 → 709.68
    assert_eq!(line(&p, "unpaid_absence"), dec!(-709.68));
    assert_eq!(p.days.unpaid, 2);
}

#[test]
fn an_advance_is_repaid_within_the_caps_and_the_rest_waits() {
    // Wage 4,000. The loan cap is 20% = 800.00, fines 5% = 200.00, all deductions 50% = 2,000.00.
    let mut i = input((2026, 12), vec![contract(dec!(3000), dec!(1000), dec!(0))]);
    i.advances =
        vec![Advance {
            id: "adv-1".into(), label: t!("Salary advance", "سلفة راتب"), outstanding: dec!(6000), instalment: dec!(2000)
        }];
    i.items = vec![Item {
        id: "fine-1".into(),
        category: Category::Fine,
        label: t!("Disciplinary fine", "جزاء تأديبي"),
        amount: dec!(300),
        recurring: false,
        held_back: dec!(0),
    }];
    let p = calculate(&rules(), &i);
    adds_up(&p);
    let advance = p.lines.iter().find(|l| l.code == "advance").unwrap();
    // Instalment 2,000 asked, 800.00 allowed, 1,200.00 waits.
    assert_eq!(advance.amount, dec!(800.00));
    assert_eq!(advance.carried, dec!(1200.00));
    let fine = p.lines.iter().find(|l| l.code == "fine").unwrap();
    // 300 asked, 200.00 allowed, 100.00 waits.
    assert_eq!((fine.amount, fine.carried), (dec!(200.00), dec!(100.00)));
    // 4,000 − 800 − 200
    assert_eq!(p.net, dec!(3000.00));
    assert!(has(&p, "DEDUCTIONS_CAPPED"));

    // The month after, the 100.00 held back are asked for again; nothing new is due.
    i.items[0].amount = dec!(0);
    i.items[0].held_back = dec!(100);
    let p = calculate(&rules(), &i);
    adds_up(&p);
    let fine = p.lines.iter().find(|l| l.code == "fine").unwrap();
    assert_eq!((fine.amount, fine.carried), (dec!(100.00), dec!(0)));
    assert_eq!(fine.explain.formula.as_ref().unwrap().en, "0.00 + 100.00");
}

#[test]
fn expenses_paid_back_are_not_wage() {
    // Wage 4,000; 3,000 of expenses paid back do not raise the caps: fines stay at 5% of 4,000 = 200.00.
    let mut i = input((2026, 12), vec![contract(dec!(4000), dec!(0), dec!(0))]);
    let item = |id: &str, category, amount| Item {
        id: id.into(),
        category,
        label: t!("Item", "بند"),
        amount,
        recurring: false,
        held_back: dec!(0),
    };
    i.items = vec![item("r", Category::Reimbursement, dec!(3000)), item("f", Category::Fine, dec!(500))];
    let p = calculate(&rules(), &i);
    adds_up(&p);
    assert_eq!(line(&p, "fine"), dec!(200.00));
    assert_eq!(p.net, dec!(6800.00));
}

#[test]
fn a_uae_national_pays_into_the_pension_and_so_does_the_employer() {
    // GPSSA, insured after 31 Oct 2023. Contract salary 26,000 is above 20,000, so no government share.
    let mut i = input((2026, 12), vec![contract(dec!(18000), dec!(6000), dec!(2000))]);
    i.uae_national = true;
    i.pension_scheme = Some("gpssa_2023".into());
    let p = calculate(&rules(), &i);
    adds_up(&p);
    // 26,000 × 11% = 2,860.00
    assert_eq!(line(&p, "pension_employee"), dec!(2860.00));
    // 26,000 × 15% = 3,900.00
    assert_eq!(line(&p, "pension_employer"), dec!(3900.00));
    assert_eq!(line(&p, "pension_government"), dec!(0));
    assert_eq!(p.net, dec!(23140.00));
    assert_eq!(p.employer_cost, dec!(3900.00));

    // Contract salary 15,000 is below 20,000: the government pays 2.5% of the employer's 15%.
    let mut i = input((2026, 12), vec![contract(dec!(10000), dec!(4000), dec!(1000))]);
    i.uae_national = true;
    i.pension_scheme = Some("gpssa_2023".into());
    let p = calculate(&rules(), &i);
    // 15,000 × 11% = 1,650.00; × 12.5% = 1,875.00; × 2.5% = 375.00
    assert_eq!(line(&p, "pension_employee"), dec!(1650.00));
    assert_eq!(line(&p, "pension_employer"), dec!(1875.00));
    assert_eq!(line(&p, "pension_government"), dec!(375.00));
    assert_eq!(p.employer_cost, dec!(1875.00));

    // Abu Dhabi Pension Fund, member before December 2023: 5% and 15%, contribution salary at most 100,000.
    let mut i = input((2026, 12), vec![contract(dec!(80000), dec!(30000), dec!(0))]);
    i.uae_national = true;
    i.pension_scheme = Some("adpf_2000".into());
    let p = calculate(&rules(), &i);
    // 110,000 is capped at 100,000: × 5% = 5,000.00; × 15% = 15,000.00
    assert_eq!(line(&p, "pension_employee"), dec!(5000.00));
    assert_eq!(line(&p, "pension_employer"), dec!(15000.00));
}

#[test]
fn gpssa_sets_the_contribution_salary_in_january() {
    // 15,000 in January, raised to 18,000 since: the contributions stay on 15,000 until next January.
    let mut i = input((2026, 12), vec![contract(dec!(12000), dec!(5000), dec!(1000))]);
    i.uae_national = true;
    i.pension_scheme = Some("gpssa_2023".into());
    i.pension_salary = Some(dec!(15000));
    let p = calculate(&rules(), &i);
    // 15,000 × 11% = 1,650.00; × 12.5% = 1,875.00
    assert_eq!(line(&p, "pension_employee"), dec!(1650.00));
    assert_eq!(line(&p, "pension_employer"), dec!(1875.00));
    let pension = p.lines.iter().find(|l| l.code == "pension_employee").unwrap();
    assert!(pension.explain.walk().iter().any(|n| n.rule.as_ref().is_some_and(|r| r.path == "pension.gpssa_2023.salary_set_in_january")));
    // The Abu Dhabi fund is worked out on the contract of the month: 18,000 × 11% = 1,980.00
    i.pension_scheme = Some("adpf_2023".into());
    assert_eq!(line(&calculate(&rules(), &i), "pension_employee"), dec!(1980.00));
}

#[test]
fn the_old_pension_law_has_its_own_limits() {
    let mut i = input((2026, 12), vec![contract(dec!(60000), dec!(5000), dec!(0))]);
    i.uae_national = true;
    i.pension_scheme = Some("gpssa_1999".into());
    let p = calculate(&rules(), &i);
    // At most 50,000: × 5% = 2,500.00; × 12.5% = 6,250.00; × 2.5% = 1,250.00 on top, by the government.
    assert_eq!(line(&p, "pension_employee"), dec!(2500.00));
    assert_eq!(line(&p, "pension_employer"), dec!(6250.00));
    assert_eq!(line(&p, "pension_government"), dec!(1250.00));
}

#[test]
fn pension_months_of_joining_and_leaving() {
    // Contract salary 15,500. Joined on 14 December: 18 of 31 days.
    let mut i = input((2026, 12), vec![contract(dec!(10500), dec!(4000), dec!(1000))]);
    i.uae_national = true;
    i.join_date = d(2026, 12, 14);
    let employee = |i: &PayInput, scheme: &str| {
        let mut i = i.clone();
        i.pension_scheme = Some(scheme.into());
        line(&calculate(&rules(), &i), "pension_employee")
    };
    // GPSSA takes the whole month of joining: 15,500 × 11% = 1,705.00 and × 5% = 775.00
    assert_eq!(employee(&i, "gpssa_2023"), dec!(1705.00));
    assert_eq!(employee(&i, "gpssa_1999"), dec!(775.00));
    // The Abu Dhabi fund, by days: 15,500 × 18 ÷ 31 = 9,000.00; × 11% = 990.00
    assert_eq!(employee(&i, "adpf_2023"), dec!(990.00));

    // Leaves on 18 December.
    i.join_date = d(2020, 1, 1);
    i.last_day = Some(d(2026, 12, 18));
    i.exit = Some(Exit { leave_balance_days: dec!(0), service_unpaid_days: 0 });
    // Under the law of 2023 the month is due in full, under the law of 1999 not at all.
    assert_eq!(employee(&i, "gpssa_2023"), dec!(1705.00));
    assert_eq!(employee(&i, "gpssa_1999"), dec!(0));
    // With the last day of the month worked, both are due.
    i.last_day = Some(d(2026, 12, 31));
    assert_eq!(employee(&i, "gpssa_1999"), dec!(775.00));
}

#[test]
fn a_leaver_pays_back_every_debt_out_of_the_settlement() {
    // Joined 1 January 2020, last day 10 December 2026, basic 6,000 and nothing else.
    let mut i = input((2026, 12), vec![contract(dec!(6000), dec!(0), dec!(0))]);
    i.last_day = Some(d(2026, 12, 10));
    i.exit = Some(Exit { leave_balance_days: dec!(0), service_unpaid_days: 0 });
    let item = |id: &str, category, amount| Item {
        id: id.into(),
        category,
        label: t!("Item", "بند"),
        amount,
        recurring: false,
        held_back: dec!(0),
    };
    i.items = vec![item("d", Category::Damage, dec!(2500)), item("o", Category::Overpayment, dec!(1500))];
    let p = calculate(&rules(), &i);
    adds_up(&p);
    // Salary: 6,000 × 10 ÷ 31 = 1,935.48. Half of it, 967.74, may go to debts; the rest comes out of the gratuity.
    assert_eq!(line(&p, "overpayment"), dec!(1500.00));
    assert_eq!(line(&p, "damage"), dec!(2500.00));
    assert!(p.lines.iter().all(|l| l.carried.is_zero()));
    // 2,536 days: 1.9479 years after five. 105 + 58.4384 = 163.4384 days × 200 = 32,687.68
    assert_eq!(line(&p, "gratuity"), dec!(32687.68));
    assert_eq!(p.net, dec!(30623.16));
    assert!(!has(&p, "DEDUCTIONS_CAPPED"));
}

#[test]
fn whoever_left_before_gets_a_late_settlement() {
    // Left on 20 November, recorded after November was locked and paid in full (9,000).
    let mut i = input((2026, 12), vec![contract(dec!(9000), dec!(0), dec!(0))]);
    i.last_day = Some(d(2026, 11, 20));
    let november = Period::new(2026, 11).unwrap();
    let retro = |code: &str, paid, recalculated| Retro {
        period: november,
        code: code.into(),
        label: t!("Line", "بند"),
        paid,
        recalculated,
        detail: None,
    };
    i.retro = vec![
        retro("basic", dec!(9000), dec!(6000)),
        retro("gratuity", dec!(0), dec!(20000)),
        retro("leave_encashment", dec!(0), dec!(1500)),
    ];
    i.advances = vec![Advance { id: "a".into(), label: t!("Advance", "سلفة"), outstanding: dec!(4000), instalment: dec!(500) }];
    let p = calculate(&rules(), &i);
    adds_up(&p);
    assert_eq!(line(&p, "basic"), dec!(0), "no pay for December");
    assert_eq!((line(&p, "retro_gratuity"), line(&p, "retro_leave_encashment")), (dec!(20000), dec!(1500)));
    // The ten days overpaid and the whole advance come out of the settlement.
    assert_eq!((line(&p, "overpayment"), line(&p, "advance")), (dec!(3000.00), dec!(4000.00)));
    assert_eq!(p.net, dec!(14500.00));
    assert_eq!((p.days.employed, p.from, p.to), (0, d(2026, 12, 1), d(2026, 12, 31)));
    assert!(has(&p, "LEFT_BEFORE") && p.errors().next().is_none());
}

#[test]
fn a_leaver_gets_a_final_settlement() {
    // Joined 1 June 2020, last day 18 December 2026: 2,392 days of service, no unpaid days.
    let mut i = input((2026, 12), vec![contract(dec!(12000), dec!(5000), dec!(1000))]);
    i.join_date = d(2020, 6, 1);
    i.contracts[0].effective_from = d(2020, 6, 1);
    i.last_day = Some(d(2026, 12, 18));
    i.exit = Some(Exit { leave_balance_days: dec!(14.5), service_unpaid_days: 0 });
    i.advances =
        vec![Advance {
            id: "adv-9".into(), label: t!("Salary advance", "سلفة راتب"), outstanding: dec!(1500), instalment: dec!(500)
        }];
    let p = calculate(&rules(), &i);
    adds_up(&p);
    // Salary for 1 to 18 December: 12,000 × 18 ÷ 31 = 6,967.74; 5,000 × 18 ÷ 31 = 2,903.23; 1,000 × 18 ÷ 31 = 580.65
    assert_eq!(line(&p, "basic"), dec!(6967.74));
    assert_eq!(line(&p, "housing"), dec!(2903.23));
    assert_eq!(line(&p, "transport"), dec!(580.65));
    // Years: 2,392 ÷ 365 = 6.5534. Days owed: 5 × 21 = 105, plus 1.5534 × 30 = 46.6027, total 151.6027.
    // Daily basic: 12,000 ÷ 30 = 400.0000. Gratuity: 151.6027 × 400 = 60,641.08 (cap 24 × 12,000 = 288,000).
    assert_eq!(line(&p, "gratuity"), dec!(60641.08));
    // Unused leave: 14.5 days × 400 = 5,800.00 (Art. 29(9): on the basic wage)
    assert_eq!(line(&p, "leave_encashment"), dec!(5800.00));
    // Everything still owed on the advance comes off on the last month (Art. 51(7)).
    assert_eq!(line(&p, "advance"), dec!(1500.00));
    // 6,967.74 + 2,903.23 + 580.65 + 60,641.08 + 5,800.00 − 1,500.00
    assert_eq!(p.net, dec!(75392.70));
    assert!(has(&p, "FINAL_SETTLEMENT"));
    // Gratuity and leave pay go to the variable part of the WPS record.
    assert_eq!(p.evp.leave_encashment, dec!(5800.00));
}

#[test]
fn a_contract_change_in_the_month_is_paid_in_two_parts() {
    // 8,000 until 14 December, 9,000 from 15 December.
    let mut old = contract(dec!(8000), dec!(0), dec!(0));
    old.effective_to = Some(d(2026, 12, 14));
    let mut new = contract(dec!(9000), dec!(0), dec!(0));
    new.effective_from = d(2026, 12, 15);
    let p = calculate(&rules(), &input((2026, 12), vec![old, new]));
    adds_up(&p);
    // 8,000 × 14 ÷ 31 = 3,612.90 and 9,000 × 17 ÷ 31 = 4,935.48
    assert_eq!(line(&p, "basic"), dec!(8548.38));
    let basic = p.lines.iter().find(|l| l.code == "basic").unwrap();
    assert_eq!(basic.explain.inputs.len(), 2);
    assert!(has(&p, "CONTRACT_CHANGE"));
}

#[test]
fn a_fixed_thirty_day_basis_pays_a_full_month_as_thirty_days() {
    let mut rules = rules();
    rules.policy.day_basis.value = DayBasis::Fixed30;
    // A full February is 30 days, not 28.
    let p = calculate(&rules, &input((2027, 2), vec![contract(dec!(9000), dec!(0), dec!(0))]));
    assert_eq!(line(&p, "basic"), dec!(9000.00));
    // Joined 15 February: 14 calendar days, paid as 14 of 30: 9,000 × 14 ÷ 30 = 4,200.00
    let mut i = input((2027, 2), vec![contract(dec!(9000), dec!(0), dec!(0))]);
    i.join_date = d(2027, 2, 15);
    let p = calculate(&rules, &i);
    assert_eq!(line(&p, "basic"), dec!(4200.00));
    // A full 31-day month is also 30 of 30.
    let p = calculate(&rules, &input((2026, 12), vec![contract(dec!(9000), dec!(0), dec!(0))]));
    assert_eq!(line(&p, "basic"), dec!(9000.00));
}

#[test]
fn a_working_day_basis_counts_only_working_days() {
    let mut rules = rules();
    rules.policy.day_basis.value = DayBasis::WorkingDays;
    // December 2026 has 4 Sundays (6, 13, 20, 27): 27 working days. Joined Monday 14 Dec: 18 days, of them
    // 2 Sundays (20 and 27), so 16 working days.
    let mut i = input((2026, 12), vec![contract(dec!(5400), dec!(0), dec!(0))]);
    i.join_date = d(2026, 12, 14);
    let p = calculate(&rules, &i);
    // 5,400 × 16 ÷ 27 = 3,200.00
    assert_eq!(line(&p, "basic"), dec!(3200.00));
}

#[test]
fn a_correction_of_a_locked_month_is_paid_as_a_difference() {
    let mut i = input((2026, 12), vec![contract(dec!(8500), dec!(0), dec!(0))]);
    i.retro = vec![Retro {
        period: Period::new(2026, 11).unwrap(),
        code: "basic".into(),
        label: t!("Basic salary", "الراتب الأساسي"),
        paid: dec!(8000),
        recalculated: dec!(8500),
        detail: None,
    }];
    let p = calculate(&rules(), &i);
    adds_up(&p);
    // 8,500 − 8,000 = 500.00, paid in December; November stays as it was paid.
    assert_eq!(line(&p, "retro_basic"), dec!(500.00));
    let retro = p.lines.iter().find(|l| l.code == "retro_basic").unwrap();
    assert_eq!(retro.label.en, "Basic salary for November 2026");

    // Paid too much: recovered as an overpayment, at most 20% of the wage a month.
    i.retro[0].recalculated = dec!(5000);
    let p = calculate(&rules(), &i);
    // 3,000 overpaid; 20% of 8,500 = 1,700.00 now, 1,300.00 next month.
    let over = p.lines.iter().find(|l| l.code == "overpayment").unwrap();
    assert_eq!((over.amount, over.carried), (dec!(1700.00), dec!(1300.00)));
}

#[test]
fn a_big_change_against_last_month_needs_a_reason() {
    let mut i = input((2026, 12), vec![contract(dec!(10000), dec!(0), dec!(0))]);
    i.items = vec![Item {
        id: "bonus-1".into(),
        category: Category::Bonus,
        label: t!("Year-end bonus", "مكافأة نهاية العام"),
        amount: dec!(1500),
        recurring: false,
        held_back: dec!(0),
    }];
    i.previous = Some(Previous {
        period: Period::new(2026, 11).unwrap(),
        net: dec!(10000),
        lines: vec![PreviousLine { code: "basic".into(), label: t!("Basic salary", "الراتب الأساسي"), amount: dec!(10000) }],
    });
    let p = calculate(&rules(), &i);
    let v = p.issues.iter().find(|i| i.code == "VARIANCE").unwrap();
    assert_eq!(v.severity, Severity::Warning);
    // 11,500 against 10,000 is +15%, more than the 10% threshold.
    assert_eq!(v.message.en, "Net pay 11,500.00 against November 2026 (+15%).");
    assert_eq!(v.reasons[0].en, "Year-end bonus: 0.00 → 1,500.00 (+1,500.00)");
}

#[test]
fn every_explained_rule_names_a_source() {
    let mut i = input((2026, 12), vec![contract(dec!(9000), dec!(3000), dec!(800))]);
    i.join_date = d(2026, 12, 14);
    i.time = vec![TimeEntry { date: d(2026, 12, 20), kind: TimeKind::RestDay, hours: dec!(8) }];
    i.uae_national = true;
    i.pension_scheme = Some("gpssa_1999".into());
    let p = calculate(&rules(), &i);
    let mut cited = 0;
    for line in &p.lines {
        for node in line.explain.walk() {
            if let Some(rule) = &node.rule {
                cited += 1;
                assert!(!rule.source.en.is_empty() && !rule.source.ar.is_empty(), "{}", rule.path);
                assert_eq!(rule.set, "UAE-2026.06");
            }
        }
    }
    assert!(cited >= 8, "{cited}");
}

#[test]
fn a_month_without_a_contract_is_an_error() {
    let mut c = contract(dec!(9000), dec!(0), dec!(0));
    c.effective_to = Some(d(2026, 12, 20));
    let p = calculate(&rules(), &input((2026, 12), vec![c]));
    let e = p.errors().next().unwrap();
    assert_eq!(e.code, "NO_CONTRACT");
    assert_eq!(e.message.en, "No contract covers 11 days of the month.");
}
