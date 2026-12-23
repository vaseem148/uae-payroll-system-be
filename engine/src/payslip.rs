//! One employee, one month: (contract versions, attendance, leave, one-off items, rule set) → payslip lines.
//!
//! [`calculate`] is a pure function. It reads no clock and no database, and iterates only in fixed orders, so the
//! same input always gives the same payslip, to the fils. Every line carries its explanation tree.

use crate::{
    explain::Explain,
    gratuity::{self, GratuityInput},
    leave::{self, LeaveKind, Pay},
    money::{aed, fils, num, pct, rate},
    period::{self, Period, span},
    rules::{DayBasis, GovernmentShare, HourlyWage, PartMonth, PensionScheme, RuleSet},
    t,
    text::{self, DAYS, HOURS, Text, count},
};
use chrono::{Datelike, NaiveDate};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const HUNDRED_PERCENT: Decimal = Decimal::ONE;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Contract {
    pub effective_from: NaiveDate,
    #[serde(default)]
    pub effective_to: Option<NaiveDate>,
    pub basic: Decimal,
    pub housing: Decimal,
    pub transport: Decimal,
    pub other: Decimal,
    /// Weekly rest days, 0 = Monday … 6 = Sunday.
    pub rest_days: Vec<u32>,
    /// The contractual annual air ticket. Accrued monthly as a cost of the employer.
    #[serde(default)]
    pub air_ticket_annual: Decimal,
}

impl Contract {
    pub fn gross(&self) -> Decimal {
        self.basic + self.housing + self.transport + self.other
    }

    pub fn covers(&self, date: NaiveDate) -> bool {
        self.effective_from <= date && self.effective_to.is_none_or(|to| date <= to)
    }

    fn rest_day(&self, date: NaiveDate) -> bool {
        self.rest_days.contains(&date.weekday().num_days_from_monday())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum TimeKind {
    Overtime,
    /// Overtime between 22:00 and 04:00.
    NightOvertime,
    RestDay,
    PublicHoliday,
    /// A day of absence without pay. `hours` is ignored.
    UnpaidAbsence,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TimeEntry {
    pub date: NaiveDate,
    pub kind: TimeKind,
    pub hours: Decimal,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LeaveSpan {
    pub kind: LeaveKind,
    pub from: NaiveDate,
    pub to: NaiveDate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Bonus,
    Commission,
    Allowance,
    Reimbursement,
    OtherEarning,
    Advance,
    Loan,
    Overpayment,
    Fine,
    Damage,
    CourtDebt,
    OtherDeduction,
}

impl Category {
    pub const ALL: [Category; 12] = [
        Self::Bonus,
        Self::Commission,
        Self::Allowance,
        Self::Reimbursement,
        Self::OtherEarning,
        Self::Advance,
        Self::Loan,
        Self::Overpayment,
        Self::Fine,
        Self::Damage,
        Self::CourtDebt,
        Self::OtherDeduction,
    ];

    pub fn is_deduction(self) -> bool {
        matches!(self, Self::Advance | Self::Loan | Self::Overpayment | Self::Fine | Self::Damage | Self::CourtDebt | Self::OtherDeduction)
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::Bonus => "bonus",
            Self::Commission => "commission",
            Self::Allowance => "allowance",
            Self::Reimbursement => "reimbursement",
            Self::OtherEarning => "other_earning",
            Self::Advance => "advance",
            Self::Loan => "loan",
            Self::Overpayment => "overpayment",
            Self::Fine => "fine",
            Self::Damage => "damage",
            Self::CourtDebt => "court_debt",
            Self::OtherDeduction => "other_deduction",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.code() == code)
    }

    /// The order in which deductions take their share of the 50% cap: statutory first, then debts.
    fn priority(self) -> u8 {
        match self {
            Self::CourtDebt => 1,
            Self::Advance | Self::Loan => 2,
            Self::Overpayment => 3,
            Self::Damage => 4,
            Self::Fine => 5,
            _ => 6,
        }
    }
}

/// A one-off or recurring earning or deduction that applies to this month.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Item {
    pub id: String,
    pub category: Category,
    pub label: Text,
    /// What falls due this month: 0 for a deduction that is only here for `held_back`.
    pub amount: Decimal,
    #[serde(default)]
    pub recurring: bool,
    /// For a deduction: what a cap held back in the months before, to be taken now.
    #[serde(default)]
    pub held_back: Decimal,
}

/// A salary advance with what is still owed. It is repaid in instalments, within the deduction caps.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Advance {
    pub id: String,
    pub label: Text,
    pub outstanding: Decimal,
    pub instalment: Decimal,
}

/// A correction of a locked month: the line as it was paid, and as it comes out now.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Retro {
    pub period: Period,
    pub code: String,
    pub label: Text,
    pub paid: Decimal,
    pub recalculated: Decimal,
    /// How the correct amount comes out: the line of the recalculated month.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<Explain>,
}

/// The names of the lines that are worked out from the contract, the time and the leave, and of the final settlement:
/// the lines that a correction of a locked month can change.
pub fn line_label(code: &str) -> Text {
    match code {
        "basic" => t!("Basic salary", "الراتب الأساسي"),
        "housing" => t!("Housing allowance", "بدل السكن"),
        "transport" => t!("Transport allowance", "بدل المواصلات"),
        "other_allowance" => t!("Other allowances", "بدلات أخرى"),
        "overtime" => t!("Overtime", "العمل الإضافي"),
        "overtime_night" => t!("Night overtime (22:00 to 04:00)", "العمل الإضافي الليلي (10 مساءً إلى 4 صباحًا)"),
        "rest_day_work" => t!("Work on a rest day", "العمل في يوم الراحة"),
        "public_holiday_work" => t!("Work on a public holiday", "العمل في عطلة رسمية"),
        "unpaid_absence" => t!("Unpaid absence", "غياب بدون أجر"),
        "unpaid_leave" => t!("Unpaid leave", "إجازة بدون أجر"),
        "sick_half_pay" => t!("Sick leave at half pay", "إجازة مرضية بنصف أجر"),
        "sick_unpaid" => t!("Sick leave without pay", "إجازة مرضية بدون أجر"),
        "maternity_half_pay" => t!("Maternity leave at half pay", "إجازة وضع بنصف أجر"),
        "maternity_unpaid" => t!("Maternity leave without pay", "إجازة وضع بدون أجر"),
        "gratuity" => t!("End-of-service gratuity", "مكافأة نهاية الخدمة"),
        "leave_encashment" => t!("Unused annual leave paid out", "بدل الإجازة السنوية غير المستخدمة"),
        other => Text::new(other, other),
    }
}

/// Lines of a final settlement, whether of this month or as a correction of the month in which the employee left.
pub fn is_settlement(code: &str) -> bool {
    matches!(code.strip_prefix("retro_").unwrap_or(code), "gratuity" | "leave_encashment")
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Holiday {
    pub date: NaiveDate,
    pub name: Text,
}

/// The facts of a final settlement, when the employee leaves in this month.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Exit {
    /// Unused annual leave on the last day.
    pub leave_balance_days: Decimal,
    /// Days of unpaid absence or leave during the whole service, not counted for the gratuity.
    pub service_unpaid_days: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PreviousLine {
    pub code: String,
    pub label: Text,
    pub amount: Decimal,
}

/// Last month's payslip, for the variance check.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Previous {
    pub period: Period,
    pub net: Decimal,
    pub lines: Vec<PreviousLine>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PayInput {
    pub period: Period,
    pub join_date: NaiveDate,
    /// The last day of employment, when the employee leaves.
    #[serde(default)]
    pub last_day: Option<NaiveDate>,
    #[serde(default)]
    pub probation_end: Option<NaiveDate>,
    pub uae_national: bool,
    /// Key of a scheme in the rule set's `pension`.
    #[serde(default)]
    pub pension_scheme: Option<String>,
    /// The contract salary in January of this year, or on the day of joining if that was later: what a scheme that
    /// sets its contribution salary once a year works with.
    #[serde(default)]
    pub pension_salary: Option<Decimal>,
    pub contracts: Vec<Contract>,
    #[serde(default)]
    pub time: Vec<TimeEntry>,
    #[serde(default)]
    pub leave: Vec<LeaveSpan>,
    /// Sick days that count towards the paid days (not those in probation), taken before this month in the year of
    /// service that the month starts in.
    #[serde(default)]
    pub sick_days_before: u32,
    /// Maternity days already taken before this month, for a leave that started earlier.
    #[serde(default)]
    pub maternity_days_before: u32,
    #[serde(default)]
    pub holidays: Vec<Holiday>,
    #[serde(default)]
    pub items: Vec<Item>,
    #[serde(default)]
    pub advances: Vec<Advance>,
    #[serde(default)]
    pub retro: Vec<Retro>,
    #[serde(default)]
    pub exit: Option<Exit>,
    #[serde(default)]
    pub previous: Option<Previous>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum Section {
    Earning,
    Deduction,
    /// Paid by the company on top of the salary: pension share, air ticket accrual. Not part of net pay.
    Employer,
}

/// Where an amount goes in the WPS salary file: the fixed part, or a field of the variable pay record (EVP).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum WpsPart {
    Fixed,
    Housing,
    Conveyance,
    Medical,
    Passage,
    Overtime,
    Other,
    LeaveEncashment,
    None,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Line {
    pub code: String,
    pub section: Section,
    pub label: Text,
    /// Positive for earnings and deductions alike; a reduction of earnings (unpaid days) is negative.
    pub amount: Decimal,
    pub wps: WpsPart,
    /// For a deduction held back by a cap: what is left for next month.
    #[serde(default)]
    pub carried: Decimal,
    /// The item or advance this line comes from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    pub explain: Explain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Blocks the run until it is fixed.
    Error,
    /// Needs a reason from the person who prepares the run.
    Warning,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Issue {
    pub severity: Severity,
    pub code: String,
    pub message: Text,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<Text>,
}

impl Issue {
    pub fn error(code: &str, message: Text) -> Self {
        Self { severity: Severity::Error, code: code.into(), message, reasons: Vec::new() }
    }

    pub fn warning(code: &str, message: Text) -> Self {
        Self { severity: Severity::Warning, code: code.into(), message, reasons: Vec::new() }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Days {
    pub period: u32,
    /// Calendar days employed in the month.
    pub employed: u32,
    pub unpaid: u32,
    pub half_pay: u32,
    /// The days a month counts on the day basis of the rule set.
    pub basis: Decimal,
}

/// The variable part of the WPS record, by field.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Evp {
    pub housing: Decimal,
    pub conveyance: Decimal,
    pub medical: Decimal,
    pub passage: Decimal,
    pub overtime: Decimal,
    pub other: Decimal,
    pub leave_encashment: Decimal,
}

impl Evp {
    pub fn total(&self) -> Decimal {
        self.housing + self.conveyance + self.medical + self.passage + self.overtime + self.other + self.leave_encashment
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Payslip {
    pub period: Period,
    pub rule_set: String,
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub lines: Vec<Line>,
    pub gross: Decimal,
    pub deductions: Decimal,
    pub net: Decimal,
    /// What the company pays on top of gross pay: its pension share for UAE nationals and the air ticket accrual (the
    /// government's share of a pension is not counted).
    pub employer_cost: Decimal,
    /// The WPS split of net pay: fixed + variable = net.
    pub fixed: Decimal,
    pub variable: Decimal,
    pub evp: Evp,
    pub days: Days,
    pub issues: Vec<Issue>,
    pub net_explain: Explain,
}

impl Payslip {
    pub fn errors(&self) -> impl Iterator<Item = &Issue> {
        self.issues.iter().filter(|i| i.severity == Severity::Error)
    }

    /// Amount of each line code, summed. For variance checks and retro corrections.
    pub fn by_code(&self) -> BTreeMap<String, (Text, Decimal)> {
        let mut all: BTreeMap<String, (Text, Decimal)> = BTreeMap::new();
        for line in self.lines.iter().filter(|l| l.section != Section::Employer) {
            let signed = if line.section == Section::Deduction { -line.amount } else { line.amount };
            let entry = all.entry(line.code.clone()).or_insert((line.label.clone(), Decimal::ZERO));
            entry.1 += signed;
        }
        all
    }
}

/// A stretch of days in the month under one contract version.
struct Segment<'a> {
    from: NaiveDate,
    to: NaiveDate,
    contract: &'a Contract,
    /// Days paid on the day basis.
    days: Decimal,
    /// The month's days on the day basis, for this contract (working days differ with rest days).
    basis: Decimal,
}

impl Segment<'_> {
    fn daily_gross(&self) -> Decimal {
        if self.basis.is_zero() { Decimal::ZERO } else { rate(self.contract.gross() / self.basis) }
    }
}

struct Builder<'a> {
    rules: &'a RuleSet,
    lines: Vec<Line>,
    issues: Vec<Issue>,
}

impl Builder<'_> {
    fn line(&mut self, code: &str, section: Section, wps: WpsPart, explain: Explain) {
        self.lines.push(Line {
            code: code.into(),
            section,
            label: explain.label.clone(),
            amount: explain.value,
            wps,
            carried: Decimal::ZERO,
            source_id: None,
            explain,
        });
    }
}

fn working_days(contract: &Contract, from: NaiveDate, to: NaiveDate) -> u32 {
    period::days(from, to).filter(|d| !contract.rest_day(*d)).count() as u32
}

fn segments<'a>(rules: &RuleSet, input: &'a PayInput, from: NaiveDate, to: NaiveDate) -> (Vec<Segment<'a>>, Vec<NaiveDate>) {
    let period = input.period;
    let mut found: Vec<Segment<'a>> = Vec::new();
    let mut uncovered = Vec::new();
    for day in period::days(from, to) {
        // The latest version that covers the day wins.
        let contract = input.contracts.iter().filter(|c| c.covers(day)).max_by_key(|c| c.effective_from);
        match (contract, found.last_mut()) {
            (None, _) => uncovered.push(day),
            (Some(c), Some(last)) if std::ptr::eq(last.contract, c) && last.to.succ_opt() == Some(day) => last.to = day,
            (Some(c), _) => found.push(Segment { from: day, to: day, contract: c, days: Decimal::ZERO, basis: Decimal::ZERO }),
        }
    }
    let basis_kind = rules.policy.day_basis.value;
    let whole_month = from == period.start() && to == period.end() && uncovered.is_empty();
    for s in &mut found {
        let (days, basis) = match basis_kind {
            DayBasis::CalendarDays => (span(s.from, s.to), period.days()),
            DayBasis::WorkingDays => (working_days(s.contract, s.from, s.to), working_days(s.contract, period.start(), period.end())),
            DayBasis::Fixed30 => (span(s.from, s.to), 30),
        };
        s.days = Decimal::from(days);
        s.basis = Decimal::from(basis);
    }
    if basis_kind == DayBasis::Fixed30 {
        // A full month is 30 days whatever its length; a part month is its calendar days, at most 30.
        let total: Decimal = found.iter().map(|s| s.days).sum();
        let target = if whole_month { Decimal::from(30) } else { total.min(Decimal::from(30)) };
        let mut excess = total - target;
        for s in found.iter_mut().rev() {
            if excess.is_zero() {
                break;
            }
            let change = if excess > Decimal::ZERO { excess.min(s.days) } else { excess };
            s.days -= change;
            excess -= change;
        }
    }
    (found, uncovered)
}

fn basis_rule(rules: &RuleSet) -> (&'static str, &'static str) {
    match rules.policy.day_basis.value {
        DayBasis::CalendarDays => ("Days in the month", "أيام الشهر"),
        DayBasis::Fixed30 => ("Days in a month, fixed", "أيام الشهر، ثابتة"),
        DayBasis::WorkingDays => ("Working days in the month", "أيام العمل في الشهر"),
    }
}

/// One fixed component (basic, housing, transport, other) over the segments of the month.
fn component(rules: &RuleSet, segments: &[Segment<'_>], label: Text, pick: fn(&Contract) -> Decimal) -> Option<Explain> {
    if segments.iter().all(|s| pick(s.contract).is_zero()) {
        return None;
    }
    let (basis_en, basis_ar) = basis_rule(rules);
    let part = |s: &Segment<'_>| {
        let monthly = pick(s.contract);
        let amount = if s.days == s.basis { monthly } else { fils(monthly * s.days / s.basis) };
        let from_to = Text::new(
            format!("{} to {}", text::date(s.from).en, text::date(s.to).en),
            format!("من {} إلى {}", text::date(s.from).ar, text::date(s.to).ar),
        );
        let formula = if s.days == s.basis {
            t!("Full month", "شهر كامل")
        } else {
            Text::new(
                format!("{} × {} ÷ {}", aed(monthly), num(s.days), num(s.basis)),
                format!("{} × {} ÷ {}", aed(monthly), num(s.days), num(s.basis)),
            )
        };
        Explain::aed(label.clone(), amount)
            .formula(formula)
            .input(Explain::aed(t!("Monthly amount in the contract", "المبلغ الشهري في العقد"), monthly).note(Text::new(
                format!("Contract version from {}", text::date(s.contract.effective_from).en),
                format!("نسخة العقد منذ {}", text::date(s.contract.effective_from).ar),
            )))
            .input(Explain::days(t!("Days paid", "الأيام المدفوعة"), s.days).note(from_to))
            .input(Explain::days(Text::new(basis_en, basis_ar), s.basis).rule(rules, "policy.day_basis"))
    };
    if let [only] = segments {
        return Some(part(only));
    }
    let parts: Vec<Explain> = segments.iter().filter(|s| !pick(s.contract).is_zero() || !s.days.is_zero()).map(part).collect();
    let total: Decimal = parts.iter().map(|p| p.value).sum();
    let formula = parts.iter().map(|p| aed(p.value)).collect::<Vec<_>>().join(" + ");
    Some(
        Explain::aed(label, total)
            .formula(Text::new(formula.clone(), formula))
            .note(t!("The contract changed during the month.", "تغير العقد خلال الشهر."))
            .inputs(parts),
    )
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Reduction {
    UnpaidAbsence,
    UnpaidLeave,
    SickHalf,
    SickUnpaid,
    SickProbation,
    MaternityHalf,
    MaternityUnpaid,
}

impl Reduction {
    fn code(self) -> &'static str {
        match self {
            Self::UnpaidAbsence => "unpaid_absence",
            Self::UnpaidLeave => "unpaid_leave",
            Self::SickHalf => "sick_half_pay",
            Self::SickUnpaid | Self::SickProbation => "sick_unpaid",
            Self::MaternityHalf => "maternity_half_pay",
            Self::MaternityUnpaid => "maternity_unpaid",
        }
    }

    fn label(self) -> Text {
        match self {
            Self::SickProbation => t!("Sick leave in probation, without pay", "إجازة مرضية خلال فترة التجربة، بدون أجر"),
            _ => line_label(self.code()),
        }
    }

    fn share(self) -> Decimal {
        match self {
            Self::SickHalf | Self::MaternityHalf => Decimal::new(5, 1),
            _ => HUNDRED_PERCENT,
        }
    }

    fn rule(self) -> &'static str {
        match self {
            Self::SickHalf => "sick_leave.half_pay_days",
            Self::SickUnpaid => "sick_leave.unpaid_days",
            Self::SickProbation => "sick_leave.paid_in_probation",
            Self::MaternityHalf => "maternity.half_pay_days",
            Self::MaternityUnpaid => "maternity.extra_unpaid_days",
            Self::UnpaidAbsence | Self::UnpaidLeave => "policy.day_basis",
        }
    }
}

/// The pay of each employed day: full unless leave or absence says otherwise.
fn day_pay(rules: &RuleSet, input: &PayInput, segments: &[Segment<'_>]) -> (BTreeMap<NaiveDate, Reduction>, Vec<Issue>) {
    let mut reductions = BTreeMap::new();
    let mut issues = Vec::new();
    let employed: Vec<NaiveDate> = segments.iter().flat_map(|s| period::days(s.from, s.to)).collect();
    let counts = |day: &NaiveDate| -> bool {
        // On a working-day basis, a rest day is not paid anyway, so it is not taken away either.
        let contract = segments.iter().find(|s| s.from <= *day && *day <= s.to).map(|s| s.contract);
        rules.policy.day_basis.value != DayBasis::WorkingDays || contract.is_some_and(|c| !c.rest_day(*day))
    };
    let mut leave_days: BTreeMap<NaiveDate, LeaveKind> = BTreeMap::new();
    let mut spans = input.leave.clone();
    spans.sort_by_key(|s| (s.from, s.kind));
    let mut overlaps = Vec::new();
    for s in &spans {
        for day in period::days(s.from, s.to).filter(|d| employed.contains(d)) {
            if leave_days.insert(day, s.kind).is_some() {
                overlaps.push(day);
            }
        }
    }
    if !overlaps.is_empty() {
        let mut issue = Issue::error("LEAVE_OVERLAP", t!("Two leaves fall on the same days.", "إجازتان في الأيام نفسها."));
        issue.reasons.push(dates_note(&overlaps));
        issues.push(issue);
    }
    let sick: Vec<NaiveDate> = leave_days.iter().filter(|(_, k)| **k == LeaveKind::Sick).map(|(d, _)| *d).collect();
    let sick_pay = leave::sick_pay(rules, input.join_date, input.probation_end, input.period.start(), input.sick_days_before, &sick);
    for (day, pay) in sick.iter().zip(sick_pay) {
        match pay {
            Pay::Half => reductions.insert(*day, Reduction::SickHalf),
            Pay::None if input.probation_end.is_some_and(|end| *day <= end) => reductions.insert(*day, Reduction::SickProbation),
            Pay::None => reductions.insert(*day, Reduction::SickUnpaid),
            Pay::Full => None,
        };
    }
    let maternity: Vec<NaiveDate> = leave_days.iter().filter(|(_, k)| **k == LeaveKind::Maternity).map(|(d, _)| *d).collect();
    let maternity_pay = leave::maternity_pay(rules, input.maternity_days_before, maternity.len() as u32);
    for (day, pay) in maternity.iter().zip(maternity_pay) {
        match pay {
            Pay::Half => reductions.insert(*day, Reduction::MaternityHalf),
            Pay::None => reductions.insert(*day, Reduction::MaternityUnpaid),
            Pay::Full => None,
        };
    }
    for (day, kind) in &leave_days {
        if leave::flat_pay(*kind) == Pay::None && !matches!(kind, LeaveKind::Sick | LeaveKind::Maternity) {
            reductions.insert(*day, Reduction::UnpaidLeave);
        }
    }
    let mut absences: Vec<NaiveDate> = input.time.iter().filter(|e| e.kind == TimeKind::UnpaidAbsence).map(|e| e.date).collect();
    absences.sort();
    absences.dedup();
    for day in absences {
        if !employed.contains(&day) {
            continue;
        }
        if leave_days.contains_key(&day) {
            issues.push(Issue::warning(
                "ABSENCE_ON_LEAVE",
                Text::new(
                    format!("An absence on {} falls on approved leave and is ignored.", text::date(day).en),
                    format!("غياب في {} يقع ضمن إجازة معتمدة ويتم تجاهله.", text::date(day).ar),
                ),
            ));
            continue;
        }
        reductions.insert(day, Reduction::UnpaidAbsence);
    }
    reductions.retain(|d, _| counts(d));
    (reductions, issues)
}

fn reduction_lines(b: &mut Builder<'_>, segments: &[Segment<'_>], reductions: &BTreeMap<NaiveDate, Reduction>, fixed_total: Decimal) {
    let mut by_kind: BTreeMap<Reduction, Vec<NaiveDate>> = BTreeMap::new();
    for (day, kind) in reductions {
        by_kind.entry(*kind).or_default().push(*day);
    }
    let mut left = fixed_total;
    for (kind, days) in by_kind {
        let mut parts = Vec::new();
        for s in segments {
            let away = days.iter().filter(|d| s.from <= **d && **d <= s.to).count() as u32;
            if away == 0 {
                continue;
            }
            // With 30 days in every month, a whole February away is the 30 days it was paid for, not 28.
            let n = if away == span(s.from, s.to) { s.days } else { Decimal::from(away).min(s.days) };
            let daily = s.daily_gross();
            let amount = fils(n * daily * kind.share());
            let words = count(n, &DAYS);
            let formula = if kind.share() == HUNDRED_PERCENT {
                Text::new(format!("{} × {}", words.en, num(daily)), format!("{} × {}", words.ar, num(daily)))
            } else {
                Text::new(
                    format!("{} × {} × {}", words.en, num(daily), pct(kind.share())),
                    format!("{} × {} × {}", words.ar, num(daily), pct(kind.share())),
                )
            };
            parts.push(
                Explain::aed(kind.label(), -amount)
                    .formula(formula)
                    .rule(b.rules, kind.rule())
                    .input(Explain::days(t!("Days", "الأيام"), n).note(dates_note(&days)))
                    .input(
                        Explain::aed(t!("Daily wage", "الأجر اليومي"), daily)
                            .formula(Text::new(
                                format!("{} ÷ {}", aed(s.contract.gross()), num(s.basis)),
                                format!("{} ÷ {}", aed(s.contract.gross()), num(s.basis)),
                            ))
                            .rule(b.rules, "policy.day_basis"),
                    ),
            );
        }
        let asked: Decimal = parts.iter().map(|p| p.value).sum();
        let total = asked.max(-left);
        left += total;
        let mut explain = if parts.len() == 1 { parts.remove(0) } else { Explain::aed(kind.label(), asked).inputs(parts) };
        if total != asked {
            explain.value = total;
            explain = explain.note(Text::new(
                format!("Never more than the fixed pay of these days: {} instead of {}.", aed(total), aed(asked)),
                format!("لا يتجاوز أبدًا الأجر الثابت عن هذه الأيام: {} بدلًا من {}.", aed(total), aed(asked)),
            ));
        }
        b.line(kind.code(), Section::Earning, WpsPart::Fixed, explain);
    }
}

fn dates_note(days: &[NaiveDate]) -> Text {
    let en: Vec<String> = days.iter().map(|d| text::date(*d).en).collect();
    let ar: Vec<String> = days.iter().map(|d| text::date(*d).ar).collect();
    Text::new(en.join(", "), ar.join("، "))
}

fn time_lines(b: &mut Builder<'_>, input: &PayInput, segments: &[Segment<'_>]) {
    let rules = b.rules;
    let per_day = rules.hours.per_day.value;
    let divisor = rules.overtime.hourly_divisor_days.value;
    let mut by_kind: BTreeMap<TimeKind, Vec<Explain>> = BTreeMap::new();
    let mut entries: Vec<&TimeEntry> = input.time.iter().filter(|e| e.kind != TimeKind::UnpaidAbsence).collect();
    entries.sort_by_key(|e| (e.date, e.kind));
    let mut daily_overtime: BTreeMap<NaiveDate, Decimal> = BTreeMap::new();
    for e in entries {
        let Some(s) = segments.iter().find(|s| s.from <= e.date && e.date <= s.to) else {
            b.issues.push(Issue::warning(
                "TIME_OUTSIDE_EMPLOYMENT",
                Text::new(
                    format!("Hours on {} fall outside the employment and are not paid.", text::date(e.date).en),
                    format!("ساعات في {} تقع خارج فترة العمل ولا تُدفع.", text::date(e.date).ar),
                ),
            ));
            continue;
        };
        let (premium_path, premium) = match e.kind {
            TimeKind::Overtime => ("overtime.normal_premium", rules.overtime.normal_premium.value),
            TimeKind::NightOvertime => ("overtime.night_premium", rules.overtime.night_premium.value),
            TimeKind::RestDay => ("overtime.rest_day_premium", rules.overtime.rest_day_premium.value),
            TimeKind::PublicHoliday => ("overtime.holiday_premium", rules.overtime.holiday_premium.value),
            TimeKind::UnpaidAbsence => continue,
        };
        let holiday = input.holidays.iter().find(|h| h.date == e.date);
        b.issues.extend(time_issues(input, e, s.contract, holiday.is_some()));
        let mut day_label = text::date(e.date);
        if let Some(h) = holiday {
            day_label = Text::new(format!("{}, {}", day_label.en, h.name.en), format!("{}، {}", day_label.ar, h.name.ar));
        }
        let hourly = |monthly: Decimal| rate(monthly / divisor / per_day);
        let hourly_node = |label: Text, monthly: Decimal| {
            let formula = format!("{} ÷ {} ÷ {}", aed(monthly), num(divisor), num(per_day));
            Explain::aed(label, hourly(monthly)).formula(Text::new(formula.clone(), formula)).rule(rules, "overtime.hourly_divisor_days")
        };
        let basic = hourly(s.contract.basic);
        let words = count(e.hours, &HOURS);
        let mut node = Explain::aed(day_label, Decimal::ZERO)
            .rule(rules, premium_path)
            .input(Explain::hours(t!("Hours", "الساعات"), e.hours))
            .input(hourly_node(t!("Basic hourly wage", "الأجر الأساسي للساعة"), s.contract.basic));
        let calculation = if matches!(e.kind, TimeKind::Overtime | TimeKind::NightOvertime) {
            *daily_overtime.entry(e.date).or_default() += e.hours;
            // Art. 19(2) and (3): the basic wage of the hours, and the premium on it.
            let factor = HUNDRED_PERCENT + premium;
            node.value = fils(e.hours * basic * factor);
            format!("{} × {}", num(basic), pct(factor))
        } else {
            // Art. 19(4) and 28(2): the normal wage of the day, allowances included, and the premium on the basic wage.
            let whole = match rules.overtime.day_off_wage.value {
                HourlyWage::Whole => s.contract.gross(),
                HourlyWage::Basic => s.contract.basic,
            };
            node = node.input(Explain {
                rule: rules.cite("overtime.day_off_wage"),
                ..hourly_node(t!("Normal hourly wage", "الأجر المعتاد للساعة"), whole)
            });
            node.value = fils(e.hours * (hourly(whole) + basic * premium));
            format!("({} + {} × {})", num(hourly(whole)), num(basic), pct(premium))
        };
        let node = node
            .formula(Text::new(format!("{} × {calculation}", words.en), format!("{} × {calculation}", words.ar)))
            .input(Explain::rate(t!("Premium", "العلاوة"), premium).rule(rules, premium_path));
        by_kind.entry(e.kind).or_default().push(node);
    }
    let max = rules.hours.max_overtime_per_day.value;
    for (day, hours) in daily_overtime {
        if hours > max {
            b.issues.push(Issue::warning(
                "OVERTIME_LIMIT",
                Text::new(
                    format!("{} h of overtime on {}: the law allows at most {} h a day.", num(hours), text::date(day).en, num(max)),
                    format!(
                        "العمل الإضافي في {}: {}، والحد الأقصى الذي يسمح به القانون يوميًا: {}.",
                        text::date(day).ar,
                        count(hours, &HOURS).ar,
                        count(max, &HOURS).ar
                    ),
                ),
            ));
        }
    }
    for (kind, nodes) in by_kind {
        let code = match kind {
            TimeKind::Overtime => "overtime",
            TimeKind::NightOvertime => "overtime_night",
            TimeKind::RestDay => "rest_day_work",
            TimeKind::PublicHoliday => "public_holiday_work",
            TimeKind::UnpaidAbsence => continue,
        };
        let total: Decimal = nodes.iter().map(|n| n.value).sum();
        let hours: Decimal = nodes.iter().filter_map(|n| n.inputs.first().map(|h| h.value)).sum();
        let on_days = count(nodes.len() as u32, &DAYS);
        let hours = count(hours, &HOURS);
        let explain = Explain::aed(line_label(code), total)
            .formula(Text::new(format!("{} on {}", hours.en, on_days.en), format!("{} ({})", hours.ar, on_days.ar)))
            .inputs(nodes);
        b.line(code, Section::Earning, WpsPart::Overtime, explain);
    }
}

/// Warnings for hours that do not fit their day: they are paid as entered, but somebody should look.
fn time_issues(input: &PayInput, e: &TimeEntry, contract: &Contract, holiday: bool) -> Vec<Issue> {
    let mut issues = Vec::new();
    let date = text::date(e.date);
    let mut warn = |code: &str, en: String, ar: String| issues.push(Issue::warning(code, Text::new(en, ar)));
    if e.kind == TimeKind::PublicHoliday && !holiday {
        warn(
            "NOT_A_HOLIDAY",
            format!("{} is paid as a public holiday but is not in the holiday calendar.", date.en),
            format!("{} مدفوع على أنه عطلة رسمية، لكنه غير موجود في تقويم العطلات.", date.ar),
        );
    }
    if e.kind == TimeKind::RestDay && !contract.rest_day(e.date) {
        warn(
            "NOT_A_REST_DAY",
            format!("{} is paid as a rest day but is a working day in the contract.", date.en),
            format!("{} مدفوع على أنه يوم راحة، لكنه يوم عمل في العقد.", date.ar),
        );
    }
    let ordinary = matches!(e.kind, TimeKind::Overtime | TimeKind::NightOvertime);
    if ordinary && (holiday || contract.rest_day(e.date)) {
        warn(
            "OVERTIME_ON_DAY_OFF",
            format!("{} is a day off, but its hours are paid as ordinary overtime.", date.en),
            format!("{} يوم راحة أو عطلة، لكن ساعاته مدفوعة على أنها عمل إضافي عادي.", date.ar),
        );
    }
    let other_kind = |k: TimeKind| input.time.iter().any(|t| t.date == e.date && t.kind == k);
    if e.kind == TimeKind::RestDay && other_kind(TimeKind::PublicHoliday) {
        warn(
            "DAY_OFF_TWICE",
            format!("{} is paid both as a rest day and as a public holiday.", date.en),
            format!("{} مدفوع مرتين: مرة على أنه يوم راحة ومرة على أنه عطلة رسمية.", date.ar),
        );
    }
    if input.leave.iter().any(|l| l.from <= e.date && e.date <= l.to) {
        warn(
            "HOURS_ON_LEAVE",
            format!("Hours are paid on {}, a day of approved leave.", date.en),
            format!("ساعات عمل مدفوعة في {}، وهو يوم إجازة معتمدة.", date.ar),
        );
    }
    issues
}

/// A deduction that waits for its share of the caps.
struct Wanted {
    code: String,
    category: Option<Category>,
    label: Text,
    requested: Decimal,
    source_id: Option<String>,
    detail: Explain,
    /// Pension and final-settlement recoveries are not held to the monthly loan cap.
    statutory: bool,
}

/// Takes the deductions within their caps. `settlement`: for a leaver, the gratuity and leave pay, which also stand in
/// for what is owed; None for everybody else.
fn allocate(b: &mut Builder<'_>, wanted: Vec<Wanted>, base: Decimal, daily: Decimal, settlement: Option<Decimal>) {
    let rules = b.rules;
    let d = &rules.deductions;
    let total_cap = fils(base * d.total_cap.value);
    let mut total_left = total_cap;
    let mut caps: BTreeMap<&'static str, (Decimal, &'static str)> = BTreeMap::new();
    caps.insert("court_debt", (fils(base * d.court_cap.value), "deductions.court_cap"));
    caps.insert("loan", (fils(base * d.loan_cap.value), "deductions.loan_cap"));
    caps.insert("overpayment", (fils(base * d.overpayment_cap.value), "deductions.overpayment_cap"));
    caps.insert("damage", (fils(daily * d.damage_days_cap.value), "deductions.damage_days_cap"));
    caps.insert("fine", (fils(base * d.fine_cap.value), "deductions.fine_cap"));
    let group = |c: Option<Category>| -> Option<&'static str> {
        match c? {
            Category::CourtDebt => Some("court_debt"),
            Category::Advance | Category::Loan => Some("loan"),
            Category::Overpayment => Some("overpayment"),
            Category::Damage => Some("damage"),
            Category::Fine => Some("fine"),
            _ => None,
        }
    };
    let mut ordered = wanted;
    // Pension first, then by priority; within a priority, in the order given.
    ordered.sort_by_key(|w| if w.statutory && w.category.is_none() { 0 } else { w.category.map_or(6, |c| c.priority()) });
    let mut capped = Vec::new();
    let mut settlement_left = settlement.unwrap_or_default();
    for w in ordered {
        let mut limits: Vec<Explain> = Vec::new();
        let is_pension = w.statutory && w.category.is_none();
        // On the last month there is no next month to wait for: what is owed comes out of the wage within the 50%, and
        // then out of the gratuity and leave pay (Art. 51(7)).
        let recover =
            settlement.is_some() && rules.gratuity.debts_recovered.value && w.category.is_some_and(|c| c != Category::OtherDeduction);
        let allowed = if is_pension {
            // Statutory: taken first, never more than was earned, and it uses up its part of the 50%.
            let a = w.requested.min(base);
            if a < w.requested {
                limits.push(Explain::aed(t!("Earned this month", "المكتسب هذا الشهر"), base));
            }
            total_left = (total_left - a).max(Decimal::ZERO);
            a
        } else if recover {
            // The cap for loans is the company's own, for instalments; the others are the law's and hold for the wage.
            let kind = group(w.category).filter(|g| *g != "loan");
            let cap = kind.and_then(|g| caps.get_mut(g));
            let from_wage = w.requested.min(total_left).min(cap.as_ref().map_or(total_left, |c| c.0));
            if let Some(cap) = cap {
                cap.0 -= from_wage;
            }
            let from_settlement = (w.requested - from_wage).min(settlement_left);
            settlement_left -= from_settlement;
            total_left -= from_wage;
            if from_settlement > Decimal::ZERO {
                limits.push(
                    Explain::aed(t!("Recovered from the final settlement", "مسترد من التسوية النهائية"), from_settlement)
                        .rule(rules, "gratuity.debts_recovered"),
                );
            }
            from_wage + from_settlement
        } else {
            let mut a = w.requested;
            let cap = group(w.category).and_then(|g| caps.get(g).copied());
            if let Some((left, path)) = cap
                && a > left
            {
                limits
                    .push(Explain::aed(t!("Cap for this kind of deduction", "الحد الأقصى لهذا النوع من الاستقطاع"), left).rule(rules, path));
                a = left;
            }
            if a > total_left {
                limits.push(
                    Explain::aed(t!("What is left of the 50% cap", "المتبقي من حد 50%"), total_left).rule(rules, "deductions.total_cap"),
                );
                a = total_left;
            }
            let a = a.max(Decimal::ZERO);
            if let Some(g) = group(w.category)
                && let Some(entry) = caps.get_mut(g)
            {
                entry.0 -= a;
            }
            total_left -= a;
            a
        };
        let carried = w.requested - allowed;
        let mut explain = w.detail;
        explain.value = allowed;
        let took_from_settlement = recover && !limits.is_empty();
        if carried > Decimal::ZERO || took_from_settlement {
            explain = explain.inputs(limits);
        }
        if carried > Decimal::ZERO {
            let (asked, taken, rest) = (aed(w.requested), aed(allowed), aed(carried));
            let (note, short) = if settlement.is_some() {
                (
                    Text::new(
                        format!("{asked} asked, {taken} taken; {rest} is still owed after the final settlement."),
                        format!("المطلوب {asked}، المستقطع {taken}؛ ويبقى {rest} مستحقًا بعد التسوية النهائية."),
                    ),
                    t!("still owed", "يبقى مستحقًا"),
                )
            } else {
                (
                    Text::new(
                        format!("{asked} asked, {taken} taken; {rest} waits for next month."),
                        format!("المطلوب {asked}، المستقطع {taken}؛ ويُرحّل {rest} إلى الشهر القادم."),
                    ),
                    t!("carried forward", "يُرحّل"),
                )
            };
            explain = explain.note(note).input(
                Explain::aed(t!("Cap base: this month's wage", "أساس الحد: أجر هذا الشهر"), base).rule(rules, "deductions.total_cap"),
            );
            capped.push(Text::new(format!("{}: {rest} {}", w.label.en, short.en), format!("{}: {} {rest}", w.label.ar, short.ar)));
        }
        b.lines.push(Line {
            code: w.code,
            section: Section::Deduction,
            label: w.label,
            amount: allowed,
            wps: WpsPart::None,
            carried,
            source_id: w.source_id,
            explain,
        });
    }
    if !capped.is_empty() {
        let mut issue = Issue::warning(
            "DEDUCTIONS_CAPPED",
            Text::new(
                format!("Deductions were held to their limits (at most {} together this month).", aed(total_cap)),
                format!("خُفّضت الاستقطاعات إلى حدودها القصوى (بحد أقصى {} لجميعها هذا الشهر).", aed(total_cap)),
            ),
        );
        issue.reasons = capped;
        b.issues.push(issue);
    }
}

/// The salary that the pension contributions of the month are worked out on, with how it comes out. None when the
/// scheme takes no contribution for the month.
fn contribution_salary(
    rules: &RuleSet,
    scheme: &PensionScheme,
    key: &str,
    input: &PayInput,
    gross: Decimal,
    employed: u32,
) -> Option<Explain> {
    let path = |field: &str| format!("pension.{key}.{field}");
    let period = input.period;
    let set_in_january = scheme.salary_set_in_january.value;
    let contract = if set_in_january { input.pension_salary.unwrap_or(gross) } else { gross };
    let (min, max) = (scheme.min_salary.value, scheme.max_salary.value);
    let salary = contract.clamp(min, max);
    let mut node = Explain::aed(t!("Contribution salary", "راتب حساب الاشتراك"), salary)
        .formula(Text::new(
            format!("contract salary {} within {} to {}", aed(contract), aed(min), aed(max)),
            format!("راتب العقد {} ضمن {} إلى {}", aed(contract), aed(min), aed(max)),
        ))
        .rule(rules, &path("max_salary"));
    if set_in_january && contract != gross {
        node = node.input(
            Explain::aed(t!("Contract salary of January, or of the month of joining", "راتب العقد في يناير أو في شهر الالتحاق"), contract)
                .rule(rules, &path("salary_set_in_january"))
                .note(Text::new(
                    format!("The contract salary now, {}, counts from next January.", aed(gross)),
                    format!("راتب العقد الحالي، {}، يُحتسب اعتبارًا من يناير القادم.", aed(gross)),
                )),
        );
    }
    // Leaving decides before joining: somebody who does both in one month has left.
    let left = input.last_day.is_some_and(|l| period.contains(l) && l < period.end());
    let joined = period.contains(input.join_date) && input.join_date > period.start();
    let (part, field) = match (left, joined) {
        (true, _) => (scheme.month_of_leaving.value, "month_of_leaving"),
        (_, true) => (scheme.month_of_joining.value, "month_of_joining"),
        _ => return Some(node),
    };
    match part {
        PartMonth::NotDue => None,
        PartMonth::WholeMonth => Some(
            node.input(Explain::days(t!("Days of the month that count", "أيام الشهر المحتسبة"), period.days()).rule(rules, &path(field))),
        ),
        PartMonth::ByDays => {
            let days = period.days();
            let base = fils(salary * Decimal::from(employed) / Decimal::from(days));
            Some(
                Explain::aed(t!("Contribution salary for the days employed", "راتب حساب الاشتراك عن أيام العمل"), base)
                    .formula(Text::new(format!("{} × {employed} ÷ {days}", aed(salary)), format!("{} × {employed} ÷ {days}", aed(salary))))
                    .rule(rules, &path(field))
                    .input(node),
            )
        }
    }
}

fn pension(b: &mut Builder<'_>, input: &PayInput, segments: &[Segment<'_>], employed: u32) -> Option<Wanted> {
    let rules = b.rules;
    let key = input.pension_scheme.as_deref()?;
    if !input.uae_national {
        return None;
    }
    let Some(scheme) = rules.pension.get(key) else {
        b.issues.push(Issue::error(
            "PENSION_SCHEME",
            Text::new(format!("Unknown pension scheme {key}."), format!("نظام تقاعد غير معروف {key}.")),
        ));
        return None;
    };
    let path = |field: &str| format!("pension.{key}.{field}");
    let salary_node = contribution_salary(rules, scheme, key, input, segments.last()?.contract.gross(), employed)?;
    let base = salary_node.value;
    // The government's share depends on the salary of a whole month, also when the month counts by days.
    let monthly =
        salary_node.walk().iter().find(|n| n.rule.as_ref().is_some_and(|r| r.path == path("max_salary"))).map_or(base, |n| n.value);
    let employee_rate = scheme.employee_rate.value;
    let employee = fils(base * employee_rate);
    let (employer_rate, government_rate) = match scheme.government_share.value {
        GovernmentShare::Additional => (scheme.employer_rate.value, scheme.government_rate.value),
        GovernmentShare::WithinEmployerBelow(limit) if monthly < limit => {
            (scheme.employer_rate.value - scheme.government_rate.value, scheme.government_rate.value)
        }
        _ => (scheme.employer_rate.value, Decimal::ZERO),
    };
    let employer = fils(base * employer_rate);
    let employer_explain = Explain::aed(t!("Pension, employer's share", "المعاش، حصة صاحب العمل"), employer)
        .formula(Text::new(format!("{} × {}", aed(base), pct(employer_rate)), format!("{} × {}", aed(base), pct(employer_rate))))
        .rule(rules, &path("employer_rate"))
        .note(scheme.name.clone())
        .input(salary_node.clone());
    b.line("pension_employer", Section::Employer, WpsPart::None, employer_explain);
    if !government_rate.is_zero() {
        let government = fils(base * government_rate);
        let explain = Explain::aed(t!("Pension, government's share", "المعاش، حصة الحكومة"), government)
            .formula(Text::new(format!("{} × {}", aed(base), pct(government_rate)), format!("{} × {}", aed(base), pct(government_rate))))
            .rule(rules, &path("government_share"))
            .note(t!("Paid by the government, not by the company.", "تدفعها الحكومة، لا الشركة."))
            .input(salary_node.clone());
        b.line("pension_government", Section::Employer, WpsPart::None, explain);
    }
    let detail = Explain::aed(t!("Pension contribution", "اشتراك التقاعد"), employee)
        .formula(Text::new(format!("{} × {}", aed(base), pct(employee_rate)), format!("{} × {}", aed(base), pct(employee_rate))))
        .rule(rules, &path("employee_rate"))
        .note(scheme.name.clone())
        .input(salary_node);
    Some(Wanted {
        code: "pension_employee".into(),
        category: None,
        label: t!("Pension contribution", "اشتراك التقاعد"),
        requested: employee,
        source_id: None,
        detail,
        statutory: true,
    })
}

/// A part of the fixed pay: its code and where it is in the contract.
type Component = (&'static str, fn(&Contract) -> Decimal);

pub fn calculate(rules: &RuleSet, input: &PayInput) -> Payslip {
    let period = input.period;
    // Somebody who left before this month and still has a correction to be paid: the payslip has no days of its own.
    let gone = input.last_day.is_some_and(|l| l < period.start()) && !input.retro.is_empty();
    let from = if gone { period.start() } else { period.start().max(input.join_date) };
    let to = if gone { period.end() } else { input.last_day.map_or(period.end(), |l| l.min(period.end())) };
    let mut b = Builder { rules, lines: Vec::new(), issues: Vec::new() };
    if from > to {
        b.issues.push(Issue::error("NOT_EMPLOYED", t!("Not employed in this month.", "غير موظف في هذا الشهر.")));
        return finish(b, input, from, from, Days { period: period.days(), ..Days::default() });
    }
    let (segments, uncovered) = if gone { (Vec::new(), Vec::new()) } else { segments(rules, input, from, to) };
    if !uncovered.is_empty() {
        let days = count(uncovered.len() as u32, &DAYS);
        let mut issue = Issue::error(
            "NO_CONTRACT",
            Text::new(format!("No contract covers {} of the month.", days.en), format!("لا يوجد عقد يغطي {} من الشهر.", days.ar)),
        );
        issue.reasons.push(dates_note(&uncovered));
        b.issues.push(issue);
    }
    let employed = if gone { 0 } else { span(from, to) };

    // Fixed pay: basic and allowances, pro rata over the contract versions of the month.
    let components: [Component; 4] =
        [("basic", |c| c.basic), ("housing", |c| c.housing), ("transport", |c| c.transport), ("other_allowance", |c| c.other)];
    for (code, pick) in components {
        if let Some(explain) = component(rules, &segments, line_label(code), pick) {
            b.line(code, Section::Earning, WpsPart::Fixed, explain);
        }
    }
    let fixed_total: Decimal = b.lines.iter().map(|l| l.amount).sum();

    // Days without full pay.
    let (reductions, day_issues) = day_pay(rules, input, &segments);
    b.issues.extend(day_issues);
    reduction_lines(&mut b, &segments, &reductions, fixed_total);

    time_lines(&mut b, input, &segments);

    // One-off and recurring earnings.
    let mut wanted = Vec::new();
    for item in &input.items {
        let note = if item.recurring {
            t!("Recurring every month", "متكرر كل شهر")
        } else {
            t!("One-off, this month", "لمرة واحدة، هذا الشهر")
        };
        if item.category.is_deduction() {
            let requested = fils(item.amount + item.held_back);
            let mut detail = Explain::aed(item.label.clone(), requested).rule(rules, "deductions.total_cap");
            detail = if item.held_back.is_zero() {
                detail.note(note)
            } else {
                let formula = format!("{} + {}", aed(item.amount), aed(item.held_back));
                detail
                    .formula(Text::new(formula.clone(), formula))
                    .input(Explain::aed(t!("Due this month", "المستحق هذا الشهر"), item.amount).note(note))
                    .input(Explain::aed(
                        t!("Held back by a cap in the months before", "مؤجل من الأشهر السابقة بسبب الحد الأقصى"),
                        item.held_back,
                    ))
            };
            wanted.push(Wanted {
                code: item.category.code().into(),
                category: Some(item.category),
                label: item.label.clone(),
                requested,
                source_id: Some(item.id.clone()),
                detail,
                statutory: false,
            });
            continue;
        }
        let explain = Explain::aed(item.label.clone(), fils(item.amount)).note(note);
        b.lines.push(Line {
            code: item.category.code().into(),
            section: Section::Earning,
            label: item.label.clone(),
            amount: fils(item.amount),
            wps: WpsPart::Other,
            carried: Decimal::ZERO,
            source_id: Some(item.id.clone()),
            explain,
        });
    }

    // Corrections of locked months, and the final settlement when it is one of them.
    let mut settlement = Decimal::ZERO;
    let mut retro: Vec<&Retro> = input.retro.iter().collect();
    retro.sort_by(|a, b| (a.period, &a.code).cmp(&(b.period, &b.code)));
    for r in retro {
        let diff = fils(r.recalculated - r.paid);
        if diff.is_zero() {
            continue;
        }
        let label = Text::new(format!("{} for {}", r.label.en, r.period.label().en), format!("{} عن {}", r.label.ar, r.period.label().ar));
        let explain = Explain::aed(label.clone(), diff)
            .formula(Text::new(
                format!("recalculated {} − paid {}", aed(r.recalculated), aed(r.paid)),
                format!("بعد إعادة الحساب {} − المدفوع {}", aed(r.recalculated), aed(r.paid)),
            ))
            .note(t!(
                "That month is locked and stays as it was paid. The difference is settled here.",
                "ذلك الشهر مقفل ويبقى كما دُفع. ويُسوّى الفرق هنا."
            ))
            .input(Explain::aed(t!("Paid then", "المدفوع حينها"), r.paid))
            .input(Explain {
                label: t!("Correct amount", "المبلغ الصحيح"),
                value: r.recalculated,
                ..r.detail.clone().unwrap_or_else(|| Explain::aed(Text::default(), r.recalculated))
            });
        if diff > Decimal::ZERO {
            if is_settlement(&r.code) {
                settlement += diff;
            }
            b.lines.push(Line {
                code: format!("retro_{}", r.code),
                section: Section::Earning,
                label,
                amount: diff,
                wps: if r.code == "leave_encashment" { WpsPart::LeaveEncashment } else { WpsPart::Other },
                carried: Decimal::ZERO,
                source_id: Some(format!("{}:{}", r.period, r.code)),
                explain,
            });
        } else {
            wanted.push(Wanted {
                code: "overpayment".into(),
                category: Some(Category::Overpayment),
                label,
                requested: -diff,
                source_id: Some(format!("{}:{}", r.period, r.code)),
                detail: Explain { value: -diff, ..explain }.rule(rules, "deductions.overpayment_cap"),
                statutory: false,
            });
        }
    }

    // The final settlement.
    let leaving = input.last_day.is_some_and(|l| l <= period.end());
    if let (Some(exit), Some(last), Some(s)) = (&input.exit, input.last_day.filter(|l| period.contains(*l)), segments.last()) {
        let basic = s.contract.basic;
        let g = gratuity::gratuity(
            rules,
            &GratuityInput {
                join_date: input.join_date,
                last_day: last,
                last_basic: basic,
                unpaid_days: exit.service_unpaid_days,
                uae_national: input.uae_national,
            },
        );
        if g.eligible {
            settlement += g.amount;
            b.line("gratuity", Section::Earning, WpsPart::Other, g.explain);
        }
        let (amount, explain) = leave::encashment(rules, exit.leave_balance_days, basic);
        if amount > Decimal::ZERO {
            settlement += amount;
            b.line("leave_encashment", Section::Earning, WpsPart::LeaveEncashment, explain);
        }
        if exit.leave_balance_days < Decimal::ZERO {
            b.issues.push(Issue::warning(
                "LEAVE_OVERDRAWN",
                Text::new(
                    format!(
                        "{} of leave more than earned were taken. Not recovered automatically.",
                        count(-exit.leave_balance_days, &DAYS).en
                    ),
                    format!("الإجازة المأخوذة تزيد على المستحق: {}. لا تُسترد تلقائيًا.", count(-exit.leave_balance_days, &DAYS).ar),
                ),
            ));
        }
    }

    // Advances: an instalment a month, or what is left on the last month.
    for a in &input.advances {
        let requested = fils(if leaving { a.outstanding } else { a.instalment.min(a.outstanding) });
        if requested <= Decimal::ZERO {
            continue;
        }
        let detail = Explain::aed(a.label.clone(), requested)
            .formula(if leaving {
                t!("everything still owed, on the last month", "كل المتبقي، في الشهر الأخير")
            } else {
                Text::new(
                    format!("instalment {}, of {} still owed", aed(a.instalment), aed(a.outstanding)),
                    format!("قسط {}، من أصل {} متبقٍ", aed(a.instalment), aed(a.outstanding)),
                )
            })
            .rule(rules, "deductions.loan_cap")
            .input(Explain::aed(t!("Still owed before this month", "المتبقي قبل هذا الشهر"), a.outstanding))
            .input(Explain::aed(t!("Monthly instalment", "القسط الشهري"), a.instalment));
        wanted.push(Wanted {
            code: "advance".into(),
            category: Some(Category::Advance),
            label: a.label.clone(),
            requested,
            source_id: Some(a.id.clone()),
            detail,
            statutory: false,
        });
    }

    if let Some(w) = pension(&mut b, input, &segments, employed) {
        wanted.insert(0, w);
    }

    // Air ticket: accrued monthly as a cost, paid when it falls due under the contract.
    if let Some(s) = segments.last()
        && s.contract.air_ticket_annual > Decimal::ZERO
    {
        let annual = s.contract.air_ticket_annual;
        let days = period.days();
        let amount = fils(annual / Decimal::from(12) * Decimal::from(employed) / Decimal::from(days));
        let explain = Explain::aed(t!("Air ticket accrual", "استحقاق تذكرة السفر"), amount)
            .formula(Text::new(
                format!("{} ÷ 12 × {employed} ÷ {days}", aed(annual)),
                format!("{} ÷ 12 × {employed} ÷ {days}", aed(annual)),
            ))
            .note(t!(
                "A cost of the company, set aside for the ticket in the contract.",
                "تكلفة على الشركة، تُخصص للتذكرة المنصوص عليها في العقد."
            ))
            .input(Explain::aed(t!("Annual ticket in the contract", "قيمة التذكرة السنوية في العقد"), annual));
        b.line("air_ticket_accrual", Section::Employer, WpsPart::None, explain);
    }

    // The base of the caps: the wage of this month. Neither the final settlement nor expenses paid back are wage.
    let base: Decimal = b
        .lines
        .iter()
        .filter(|l| l.section == Section::Earning && !is_settlement(&l.code) && l.code != Category::Reimbursement.code())
        .map(|l| l.amount)
        .sum::<Decimal>()
        .max(Decimal::ZERO);
    // "Five days' wage" for damage: the wage of a day of a month of 30 days (Art. 67), in every month.
    let days_in_month = rules.overtime.hourly_divisor_days.value;
    let daily = segments.last().map_or(Decimal::ZERO, |s| rate(s.contract.gross() / days_in_month));
    allocate(&mut b, wanted, base, daily, leaving.then_some(settlement));

    let unpaid = reductions.values().filter(|r| r.share() == HUNDRED_PERCENT).count() as u32;
    let half = reductions.len() as u32 - unpaid;
    let basis = segments.first().map_or(Decimal::ZERO, |s| s.basis);
    let days = Days { period: period.days(), employed, unpaid, half_pay: half, basis };

    if input.join_date > period.start() && period.contains(input.join_date) {
        let days = count(employed, &DAYS);
        b.issues.push(Issue::warning(
            "JOINER",
            Text::new(
                format!("Joined on {}: paid for {}.", text::date(input.join_date).en, days.en),
                format!("التحق في {}: أيام الأجر {}.", text::date(input.join_date).ar, days.ar),
            ),
        ));
    }
    if leaving && let Some(last) = input.last_day {
        let on = text::date(last);
        b.issues.push(if gone {
            Issue::warning(
                "LEFT_BEFORE",
                Text::new(
                    format!("Left on {}: this payslip only settles corrections of earlier months.", on.en),
                    format!("غادر في {}: تسوي هذه القسيمة تصحيحات الأشهر السابقة فقط.", on.ar),
                ),
            )
        } else {
            Issue::warning(
                "FINAL_SETTLEMENT",
                Text::new(
                    format!("Last day {}: final settlement with gratuity and unused leave.", on.en),
                    format!("آخر يوم {}: تسوية نهائية مع المكافأة والإجازة غير المستخدمة.", on.ar),
                ),
            )
        });
    }
    let change = input.contracts.iter().filter(|c| c.effective_from > from && c.effective_from <= to).map(|c| c.effective_from).min();
    if let Some(on) = change {
        b.issues.push(Issue::warning(
            "CONTRACT_CHANGE",
            Text::new(
                format!("A new contract version starts on {}.", text::date(on).en),
                format!("تبدأ نسخة عقد جديدة في {}.", text::date(on).ar),
            ),
        ));
    }
    finish(b, input, from, to, days)
}

fn finish(mut b: Builder<'_>, input: &PayInput, from: NaiveDate, to: NaiveDate, days: Days) -> Payslip {
    let rules = b.rules;
    let earnings: Vec<&Line> = b.lines.iter().filter(|l| l.section == Section::Earning).collect();
    let gross: Decimal = earnings.iter().map(|l| l.amount).sum();
    let deductions: Decimal = b.lines.iter().filter(|l| l.section == Section::Deduction).map(|l| l.amount).sum();
    let employer_cost: Decimal =
        b.lines.iter().filter(|l| l.code != "pension_government" && l.section == Section::Employer).map(|l| l.amount).sum();
    let net = gross - deductions;
    if net < Decimal::ZERO {
        b.issues.push(Issue::error(
            "NEGATIVE_NET",
            Text::new(format!("Net pay would be {}.", aed(net)), format!("سيكون صافي الراتب {}.", aed(net))),
        ));
    }

    // The WPS split: deductions come out of the fixed part first.
    let fixed_earned: Decimal = b.lines.iter().filter(|l| l.section == Section::Earning && l.wps == WpsPart::Fixed).map(|l| l.amount).sum();
    let mut evp = Evp::default();
    for l in b.lines.iter().filter(|l| l.section == Section::Earning) {
        match l.wps {
            WpsPart::Housing => evp.housing += l.amount,
            WpsPart::Conveyance => evp.conveyance += l.amount,
            WpsPart::Medical => evp.medical += l.amount,
            WpsPart::Passage => evp.passage += l.amount,
            WpsPart::Overtime => evp.overtime += l.amount,
            WpsPart::Other => evp.other += l.amount,
            WpsPart::LeaveEncashment => evp.leave_encashment += l.amount,
            WpsPart::Fixed | WpsPart::None => {}
        }
    }
    let fixed = (fixed_earned - deductions).max(Decimal::ZERO);
    let mut over = deductions - (fixed_earned - fixed);
    for field in [
        &mut evp.other,
        &mut evp.overtime,
        &mut evp.leave_encashment,
        &mut evp.passage,
        &mut evp.medical,
        &mut evp.conveyance,
        &mut evp.housing,
    ] {
        let take = over.min(*field).max(Decimal::ZERO);
        *field -= take;
        over -= take;
    }
    let variable = evp.total();

    let gross_node = Explain::aed(t!("Gross pay", "إجمالي الأجر"), gross)
        .formula(Text::new(format!("the sum of the earnings ({})", earnings.len()), format!("مجموع بنود الاستحقاق ({})", earnings.len())))
        .inputs(earnings.iter().map(|l| Explain::aed(l.label.clone(), l.amount)));
    let deduction_lines: Vec<&Line> = b.lines.iter().filter(|l| l.section == Section::Deduction).collect();
    let deductions_node = Explain::aed(t!("Deductions", "الاستقطاعات"), deductions)
        .formula(Text::new(
            format!("the sum of the deductions ({})", deduction_lines.len()),
            format!("مجموع الاستقطاعات ({})", deduction_lines.len()),
        ))
        .rule(rules, "deductions.total_cap")
        .inputs(deduction_lines.iter().map(|l| Explain::aed(l.label.clone(), l.amount)));
    let net_explain = Explain::aed(t!("Net pay", "صافي الراتب"), net)
        .formula(Text::new(format!("{} − {}", aed(gross), aed(deductions)), format!("{} − {}", aed(gross), aed(deductions))))
        .note(t!(
            "Every line is rounded once to the fils; net pay is their sum.",
            "يُقرّب كل بند مرة واحدة إلى أقرب فلس؛ وصافي الراتب هو مجموعها."
        ))
        .input(gross_node)
        .input(deductions_node);

    let mut payslip = Payslip {
        period: input.period,
        rule_set: rules.id.clone(),
        from,
        to,
        lines: b.lines,
        gross,
        deductions,
        net,
        employer_cost,
        fixed,
        variable,
        evp,
        days,
        issues: b.issues,
        net_explain,
    };
    if let Some(previous) = &input.previous
        && let Some(issue) = variance(rules, previous, &payslip)
    {
        payslip.issues.push(issue);
    }
    payslip
}

/// A warning when net pay moved more than the threshold against last month, with the lines that moved it.
pub fn variance(rules: &RuleSet, previous: &Previous, current: &Payslip) -> Option<Issue> {
    let threshold = rules.policy.variance_threshold.value;
    if previous.net <= Decimal::ZERO {
        return None;
    }
    let change = (current.net - previous.net) / previous.net;
    if change.abs() <= threshold {
        return None;
    }
    let mut before: BTreeMap<String, (Text, Decimal)> = BTreeMap::new();
    for l in &previous.lines {
        let entry = before.entry(l.code.clone()).or_insert((l.label.clone(), Decimal::ZERO));
        entry.1 += l.amount;
    }
    let now = current.by_code();
    let mut moved: Vec<(Decimal, Text)> = Vec::new();
    let codes: std::collections::BTreeSet<&String> = before.keys().chain(now.keys()).collect();
    for code in codes {
        let (label, was) = before.get(code).cloned().unwrap_or_default();
        let (label_now, is) = now.get(code).cloned().unwrap_or((label.clone(), Decimal::ZERO));
        let label = if label_now.en.is_empty() { label } else { label_now };
        let diff = is - was;
        if diff.abs() < Decimal::new(1, 2) {
            continue;
        }
        moved.push((
            diff.abs(),
            Text::new(
                format!("{}: {} → {} ({}{})", label.en, aed(was), aed(is), if diff > Decimal::ZERO { "+" } else { "" }, aed(diff)),
                format!("{}: من {} إلى {} ({}{})", label.ar, aed(was), aed(is), if diff > Decimal::ZERO { "+" } else { "" }, aed(diff)),
            ),
        ));
    }
    moved.sort_by_key(|m| std::cmp::Reverse(m.0));
    let mut issue = Issue::warning(
        "VARIANCE",
        Text::new(
            format!(
                "Net pay {} against {} ({}{}%).",
                aed(current.net),
                previous.period.label().en,
                if change > Decimal::ZERO { "+" } else { "" },
                num((change * Decimal::from(100)).round_dp(1))
            ),
            format!(
                "صافي الراتب {} مقارنة بـ {} ({}{}%).",
                aed(current.net),
                previous.period.label().ar,
                if change > Decimal::ZERO { "+" } else { "" },
                num((change * Decimal::from(100)).round_dp(1))
            ),
        ),
    );
    issue.reasons = moved.into_iter().take(5).map(|(_, t)| t).collect();
    Some(issue)
}
