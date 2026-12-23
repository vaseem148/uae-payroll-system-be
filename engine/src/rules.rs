//! Rules as data. A rule set is a versioned document with an effective date. Every value in it carries a label and
//! the key of its source; the engine reads values only from here, and copies the source into the explanation of
//! each number that used it. A locked run keeps the id of the set it was calculated with.
//!
//! [`defaults`] holds the two sets that the demo starts with. They are data that the seed writes into the
//! database, not constants of the calculation.

use crate::{
    money,
    text::{self, Text, count},
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    sync::OnceLock,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum Verification {
    /// Read in the official text, or in a quotation of it.
    Verified,
    /// Several consistent secondary sources, the official page could not be read.
    Likely,
    /// Common practice or a reasonable reading. The law does not say it.
    Unverified,
    /// A decision of the company, not a statutory value.
    Policy,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Source {
    pub en: String,
    pub ar: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub status: Verification,
}

/// A value with its label and the key of its source in [`RuleSet::sources`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rule<T> {
    pub value: T,
    pub label: Text,
    pub source: String,
}

fn rule<T>(value: T, en: &str, ar: &str, source: &str) -> Rule<T> {
    Rule { value, label: Text::new(en, ar), source: source.into() }
}

/// A rule as an explanation shows it: which one, its value, and where it comes from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct RuleRef {
    /// "overtime.normal_premium"
    pub path: String,
    /// Id of the rule set, "UAE-2026.06".
    pub set: String,
    pub label: Text,
    /// The value as written in the rule set: "0.25", "30", "true", "thirty".
    pub value: String,
    /// The value as people read it: "25%", "30 days", "AED 3,000", "Yes", "Basic ÷ 30". Empty in an explanation saved
    /// before it was added.
    #[serde(default)]
    #[cfg_attr(feature = "openapi", schema(required = true))]
    pub value_text: Text,
    pub source: Source,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DayBasis {
    /// A day is the monthly amount divided by the days of that month (28 to 31).
    CalendarDays,
    /// A day is a thirtieth of the month, whatever its length. A full month is 30 days.
    Fixed30,
    /// A day is the monthly amount divided by the working days of that month (without rest days).
    WorkingDays,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DailyDivisor {
    /// Basic ÷ 30.
    Thirty,
    /// Basic × 12 ÷ 365.
    Year365,
}

impl DailyDivisor {
    pub fn daily(self, monthly: Decimal) -> Decimal {
        match self {
            Self::Thirty => monthly / Decimal::from(30),
            Self::Year365 => monthly * Decimal::from(12) / Decimal::from(365),
        }
    }

    pub fn formula(self) -> (&'static str, &'static str) {
        match self {
            Self::Thirty => ("÷ 30", "÷ 30"),
            Self::Year365 => ("× 12 ÷ 365", "× 12 ÷ 365"),
        }
    }
}

/// The wage that an hour of work on a rest day or a public holiday starts from, before the premium.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HourlyWage {
    /// Basic and allowances: "the wage established for normal working days".
    Whole,
    /// Basic only.
    Basic,
}

/// Pension contributions for a month in which the employment starts or ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartMonth {
    /// The contribution of a whole month.
    WholeMonth,
    /// No contribution for the month.
    NotDue,
    /// By the days employed.
    ByDays,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GovernmentShare {
    /// The government pays its share on top of employee and employer.
    Additional,
    /// The government pays part of the employer's share when the contribution salary is below the limit.
    WithinEmployerBelow(Decimal),
    None,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PensionScheme {
    pub name: Text,
    pub employee_rate: Rule<Decimal>,
    pub employer_rate: Rule<Decimal>,
    pub government_rate: Rule<Decimal>,
    pub government_share: Rule<GovernmentShare>,
    pub min_salary: Rule<Decimal>,
    pub max_salary: Rule<Decimal>,
    /// The contribution salary is the contract salary of January (or of the month of joining) for the whole year: a
    /// raise during the year counts from the next January.
    pub salary_set_in_january: Rule<bool>,
    pub month_of_joining: Rule<PartMonth>,
    pub month_of_leaving: Rule<PartMonth>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Policy {
    pub day_basis: Rule<DayBasis>,
    /// A change of net pay by more than this share against last month is a warning that needs a reason.
    pub variance_threshold: Rule<Decimal>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Hours {
    pub per_day: Rule<Decimal>,
    pub per_week: Rule<Decimal>,
    pub max_overtime_per_day: Rule<Decimal>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Overtime {
    pub normal_premium: Rule<Decimal>,
    pub night_premium: Rule<Decimal>,
    pub rest_day_premium: Rule<Decimal>,
    pub holiday_premium: Rule<Decimal>,
    /// The wage that the hours on a rest day or a public holiday are paid at; the premium is always on the basic wage.
    pub day_off_wage: Rule<HourlyWage>,
    /// An hourly wage is the monthly wage ÷ this ÷ hours per day.
    pub hourly_divisor_days: Rule<Decimal>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Deductions {
    pub total_cap: Rule<Decimal>,
    pub loan_cap: Rule<Decimal>,
    pub overpayment_cap: Rule<Decimal>,
    pub fine_cap: Rule<Decimal>,
    pub court_cap: Rule<Decimal>,
    pub damage_days_cap: Rule<Decimal>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Gratuity {
    pub first_band_years: Rule<Decimal>,
    pub days_first_band: Rule<Decimal>,
    pub days_after: Rule<Decimal>,
    pub min_service_days: Rule<u32>,
    pub cap_months_basic: Rule<Decimal>,
    pub daily_divisor: Rule<DailyDivisor>,
    pub days_per_year: Rule<Decimal>,
    pub nationals_excluded: Rule<bool>,
    /// What a leaver still owes comes out of the gratuity and the leave pay too, not only out of the last wage.
    pub debts_recovered: Rule<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AnnualLeave {
    pub first_year_min_months: Rule<u32>,
    pub first_year_days_per_month: Rule<Decimal>,
    pub days_per_year: Rule<Decimal>,
    /// Rest days and public holidays inside an annual leave are days of leave too. False for a company whose contracts
    /// count working days only.
    pub counts_days_off: Rule<bool>,
    pub encashment_divisor: Rule<Decimal>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SickLeave {
    pub full_pay_days: Rule<u32>,
    pub half_pay_days: Rule<u32>,
    pub unpaid_days: Rule<u32>,
    pub paid_in_probation: Rule<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Maternity {
    pub full_pay_days: Rule<u32>,
    pub half_pay_days: Rule<u32>,
    pub extra_unpaid_days: Rule<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OtherLeave {
    pub parental_working_days: Rule<u32>,
    pub bereavement_spouse_days: Rule<u32>,
    pub bereavement_relative_days: Rule<u32>,
    pub study_days: Rule<u32>,
    pub study_service_years: Rule<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Wps {
    /// Salaries of a month are due on this day of the following month.
    pub due_day: Rule<u32>,
    /// Days after the due date before a payment counts as late.
    pub grace_days: Rule<u32>,
    /// The share of all salaries that must reach the employees on time.
    pub min_paid_share: Rule<Decimal>,
    /// Final dues are paid within this many days after the contract ends.
    pub final_dues_days: Rule<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RuleSet {
    pub id: String,
    pub name: Text,
    pub effective_from: chrono::NaiveDate,
    pub sources: BTreeMap<String, Source>,
    pub policy: Policy,
    pub hours: Hours,
    pub overtime: Overtime,
    pub deductions: Deductions,
    pub gratuity: Gratuity,
    pub annual_leave: AnnualLeave,
    pub sick_leave: SickLeave,
    pub maternity: Maternity,
    pub other_leave: OtherLeave,
    pub pension: BTreeMap<String, PensionScheme>,
    pub wps: Wps,
    #[serde(skip)]
    index: OnceLock<HashMap<String, RuleRef>>,
}

impl PartialEq for RuleSet {
    fn eq(&self, other: &Self) -> bool {
        serde_json::to_value(self).ok() == serde_json::to_value(other).ok()
    }
}

impl RuleSet {
    /// The rule at a dotted path, with its source: "overtime.normal_premium", "pension.gpssa_2023.employee_rate".
    pub fn cite(&self, path: &str) -> Option<RuleRef> {
        self.index().get(path).cloned()
    }

    /// Every rule of the set, in the order of the document. For the rules page.
    pub fn all(&self) -> Vec<RuleRef> {
        let mut all: Vec<RuleRef> = self.index().values().cloned().collect();
        all.sort_by(|a, b| a.path.cmp(&b.path));
        all
    }

    /// Rules whose source key is not in `sources`. A valid set has none.
    pub fn missing_sources(&self) -> Vec<String> {
        let mut missing = Vec::new();
        collect(&serde_json::to_value(self).unwrap_or_default(), "", &mut |path, rule| {
            if let Some(key) = rule.get("source").and_then(|s| s.as_str())
                && !self.sources.contains_key(key)
            {
                missing.push(format!("{path}: {key}"));
            }
        });
        missing
    }

    fn index(&self) -> &HashMap<String, RuleRef> {
        self.index.get_or_init(|| {
            let mut index = HashMap::new();
            let doc = serde_json::to_value(self).unwrap_or_default();
            collect(&doc, "", &mut |path, rule| {
                let key = rule.get("source").and_then(|s| s.as_str()).unwrap_or_default();
                let Some(source) = self.sources.get(key).cloned() else { return };
                let label = rule.get("label").and_then(|l| serde_json::from_value(l.clone()).ok()).unwrap_or_default();
                let raw = rule.get("value").cloned().unwrap_or_default();
                let value = match &raw {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                let value_text = value_text(path, &raw);
                index.insert(path.to_owned(), RuleRef { path: path.to_owned(), set: self.id.clone(), label, value, value_text, source });
            });
            index
        })
    }
}

/// A rule's value in words, from what the rule is: a share ("25%"), days, hours, months, years, dirhams, the day of a
/// month, yes or no, or one of the choices of a setting. The raw value when the rule is none of these.
fn value_text(path: &str, value: &serde_json::Value) -> Text {
    let name = path.rsplit('.').next().unwrap_or(path);
    let number = match value {
        serde_json::Value::String(s) => s.parse::<Decimal>().ok(),
        serde_json::Value::Number(n) => n.to_string().parse::<Decimal>().ok(),
        _ => None,
    };
    if let serde_json::Value::Bool(yes) = value {
        return if *yes { Text::new("Yes", "نعم") } else { Text::new("No", "لا") };
    }
    let Some(n) = number else { return choice(value) };
    if path.starts_with("hours.") {
        count(n, &text::HOURS)
    } else if name == "due_day" {
        Text::new(format!("Day {}", money::num(n)), format!("اليوم {}", money::num(n)))
    } else if name.ends_with("_salary") {
        let amount = money::aed(n);
        let amount = amount.strip_suffix(".00").unwrap_or(&amount);
        Text::new(format!("AED {amount}"), format!("{amount} درهم"))
    } else if name.contains("months") {
        count(n, &text::MONTHS)
    } else if name.ends_with("_years") {
        count(n, &text::YEARS)
    } else if name.contains("days") || name.ends_with("_divisor") {
        count(n, &text::DAYS)
    } else if ["_premium", "_rate", "_cap", "_share", "_threshold"].iter().any(|s| name.ends_with(s)) {
        Text::new(money::pct(n), money::pct(n))
    } else {
        Text::new(money::num(n), money::num(n))
    }
}

/// The choices of the settings that are words: how part months count, the daily wage of the gratuity, the wage of a day
/// off worked, the government's share of a pension.
fn choice(value: &serde_json::Value) -> Text {
    match value {
        serde_json::Value::String(s) => match s.as_str() {
            "calendar_days" => Text::new("Calendar days of the month", "أيام الشهر التقويمية"),
            "fixed30" => Text::new("30 days in every month", "30 يومًا في كل شهر"),
            "working_days" => Text::new("Working days of the month", "أيام العمل في الشهر"),
            "thirty" => Text::new("Basic ÷ 30", "الأساسي ÷ 30"),
            "year365" => Text::new("Basic × 12 ÷ 365", "الأساسي × 12 ÷ 365"),
            "whole" => Text::new("Basic and allowances", "الأساسي مع البدلات"),
            "basic" => Text::new("Basic only", "الأساسي فقط"),
            "whole_month" => Text::new("A whole month", "شهر كامل"),
            "not_due" => Text::new("Nothing", "لا شيء"),
            "by_days" => Text::new("By the days employed", "بحسب أيام العمل"),
            "additional" => Text::new("On top of the employee's and the employer's", "إضافة إلى حصتي الموظف وصاحب العمل"),
            "none" => Text::new("None", "لا توجد"),
            other => Text::new(other, other),
        },
        serde_json::Value::Object(map) => {
            match map.get("within_employer_below").and_then(|v| v.as_str()).and_then(|s| s.parse::<Decimal>().ok()) {
                Some(limit) => {
                    let limit = money::aed(limit);
                    let limit = limit.strip_suffix(".00").unwrap_or(&limit);
                    Text::new(
                        format!("Part of the employer's share, for salaries below AED {limit}"),
                        format!("جزء من حصة صاحب العمل، للرواتب الأقل من {limit} درهم"),
                    )
                }
                None => Text::new(value.to_string(), value.to_string()),
            }
        }
        other => Text::new(other.to_string(), other.to_string()),
    }
}

/// Calls `found` for every object that is a rule: it has a value, a label and a source.
fn collect(value: &serde_json::Value, path: &str, found: &mut dyn FnMut(&str, &serde_json::Map<String, serde_json::Value>)) {
    let serde_json::Value::Object(map) = value else { return };
    if map.contains_key("value") && map.contains_key("source") && map.contains_key("label") {
        found(path, map);
        return;
    }
    for (key, child) in map {
        if key == "sources" && path.is_empty() {
            continue;
        }
        let child_path = if path.is_empty() { key.clone() } else { format!("{path}.{key}") };
        collect(child, &child_path, found);
    }
}

/// The rule sets the demo starts with, as data. Each value names its source; the README lists them all.
pub mod defaults {
    use super::*;
    use rust_decimal_macros::dec;

    fn source(en: &str, ar: &str, url: Option<&str>, status: Verification) -> Source {
        Source { en: en.into(), ar: ar.into(), url: url.map(Into::into), status }
    }

    const LAW: &str = "https://faolex.fao.org/docs/pdf/uae217212E.pdf";
    const GPSSA_LIMITS: &str =
        "https://gpssa.gov.ae/pages/en/help/faq/are-there-minimum-and-maximum-limits-contribution-calculation-salary";
    const GPSSA_RATES: &str =
        "https://gpssa.gov.ae/pages/en/media-center/news/gpssa-explains-monthly-pension-contributions-government-and-private-sector";
    const GPSSA_PART_MONTH: &str =
        "https://www.gpssa.gov.ae/pages/en/help/faq/how-are-contributions-calculated-part-month-beginning-and-end-service";
    const HOURS: &str = "https://u.ae/en/information-and-services/jobs/Sector-of-employment/employment-in-the-private-sector/working-hours";
    const WAGES: &str =
        "https://u.ae/en/information-and-services/jobs/Sector-of-employment/employment-in-the-private-sector/payment-of-wages";

    fn sources() -> BTreeMap<String, Source> {
        use Verification::*;
        let law = |art: &str, art_ar: &str| {
            source(
                &format!("Federal Decree-Law No. 33 of 2021 on Labour Relations, Art. {art}"),
                &format!("المرسوم بقانون اتحادي رقم 33 لسنة 2021 بشأن تنظيم علاقات العمل، المادة {art_ar}"),
                Some(LAW),
                Verified,
            )
        };
        [
            ("fdl33-17", source(
                "Federal Decree-Law No. 33 of 2021, Art. 17(1): at most 8 hours a day or 48 a week",
                "المرسوم بقانون اتحادي رقم 33 لسنة 2021، المادة 17(1): ثماني ساعات يوميًا أو 48 ساعة أسبوعيًا كحد أقصى",
                Some(HOURS),
                Verified,
            )),
            ("fdl33-19-1", law("19(1)", "19(1)")),
            ("fdl33-19-2", law("19(2)", "19(2)")),
            ("fdl33-19-3", law("19(3)", "19(3)")),
            ("fdl33-19-4", law("19(4)", "19(4)")),
            ("fdl33-day-off", law(
                "19(4) and 28(2): the wage \"established for normal working days\" (Art. 1: basic and allowances), plus at least 50% of the basic wage",
                "19(4) و28(2): الأجر \"المقرر بالنسبة لأيام العمل العادية\" (المادة 1: الأساسي مع البدلات) مضافًا إليه 50% على الأقل من الأجر الأساسي",
            )),
            ("fdl33-25-1", law("25(1)", "25(1)")),
            ("fdl33-25-2", law("25(2)", "25(2)")),
            ("fdl33-28-2", law("28(2)", "28(2)")),
            ("fdl33-29", law("29(1)", "29(1)")),
            ("fdl33-29-7", law(
                "29(7): public holidays inside an annual leave are part of it, unless the contract is more generous",
                "29(7): تُعد العطلات التي تتخلل الإجازة السنوية جزءًا منها، ما لم يكن العقد أكثر فائدة للعامل",
            )),
            ("fdl33-29-9", law(
                "29(9) (unused leave is paid on the basic wage) and Art. 67 (a month is 30 days)",
                "29(9) (تُدفع الإجازة غير المستخدمة على أساس الأجر الأساسي) والمادة 67 (الشهر 30 يومًا)",
            )),
            ("fdl33-30", law("30", "30")),
            ("fdl33-31", law("31", "31")),
            ("fdl33-32", law("32", "32")),
            ("fdl33-51", law("51", "51")),
            ("fdl33-51-6", source(
                "Federal Decree-Law No. 33 of 2021, Art. 51(6): \"two years' wage\". Read here as 24 months of the basic wage, which the gratuity is worked out on; commentators differ, and with allowances (Art. 1) the cap would be higher",
                "المرسوم بقانون اتحادي رقم 33 لسنة 2021، المادة 51(6): \"أجر سنتين\". يُحسب هنا 24 شهرًا من الأجر الأساسي الذي تُحسب عليه المكافأة؛ وتختلف الآراء، ومع البدلات (المادة 1) يكون الحد أعلى",
                Some(LAW),
                Unverified,
            )),
            ("fdl33-51-7", source(
                "Federal Decree-Law No. 33 of 2021, Art. 51(7), and Cabinet Resolution No. 1 of 2022, Art. 29: loans, overpayments, pension contributions, fines, court debts and damages may be deducted from the end-of-service pay",
                "المرسوم بقانون اتحادي رقم 33 لسنة 2021، المادة 51(7)، وقرار مجلس الوزراء رقم 1 لسنة 2022، المادة 29: يجوز أن تُستقطع من مكافأة نهاية الخدمة القروض والمبالغ المدفوعة زيادة واشتراكات التقاعد والجزاءات وديون الأحكام القضائية والتعويضات",
                Some("https://uaelegislation.gov.ae/en/legislations/1547"),
                Verified,
            )),
            ("fdl33-53", law("53", "53")),
            ("fdl33-67", law("67: a year is 365 days and a month 30 days", "67: السنة 365 يومًا والشهر 30 يومًا")),
            ("fdl33-67-17", law(
                "67 (a month is 30 days) and Art. 17(1) (8 hours a day)",
                "67 (الشهر 30 يومًا) والمادة 17(1) (ثماني ساعات يوميًا)",
            )),
            ("policy-days", source(
                "Company policy: a part month is paid by the calendar days of that month. Where the law itself counts, a month is 30 days (Art. 67)",
                "سياسة الشركة: يُدفع الشهر الجزئي بحسب أيامه التقويمية. وحيث يحسب القانون نفسه فالشهر 30 يومًا (المادة 67)",
                None,
                Policy,
            )),
            ("policy-loan", source(
                "Company policy, stricter than the law: Art. 25(1)(a) allows loan repayments, agreed in writing and without interest, up to the 50% limit of Art. 25(2)",
                "سياسة الشركة، وهي أشد من القانون: تسمح المادة 25(1)(أ) بسداد القروض، بموافقة خطية وبدون فائدة، حتى حد 50% في المادة 25(2)",
                Some(LAW),
                Policy,
            )),
            ("mr598-2022", source(
                "Ministerial Resolution No. 598 of 2022 on the Wage Protection System: at least 80% of the wages, late after 15 days from the due date (repealed 1 June 2026)",
                "القرار الوزاري رقم 598 لسنة 2022 بشأن نظام حماية الأجور: 80% على الأقل من الأجور، ويعد التأخير بعد 15 يومًا من تاريخ الاستحقاق (أُلغي في 1 يونيو 2026)",
                Some("https://hadefpartners.com/news-insights/insights/update-to-wages-protection-system/"),
                Likely,
            )),
            ("mr340-2026", source(
                "Ministerial Resolution No. 340 of 2026 on the Wage Protection System: due on the 1st of each month, at least 85% on time",
                "القرار الوزاري رقم 340 لسنة 2026 بشأن نظام حماية الأجور: تستحق في اليوم الأول من كل شهر، و85% على الأقل في موعدها",
                Some(WAGES),
                Verified,
            )),
            ("gpssa-57-2023", source(
                "Federal Decree-Law No. 57 of 2023 on Pensions (GPSSA), insured from 31 Oct 2023: 11% insured, 15% employer, of which the government pays 2.5% for salaries below AED 20,000",
                "المرسوم بقانون اتحادي رقم 57 لسنة 2023 في شأن المعاشات (الهيئة العامة للمعاشات)، المؤمن عليه منذ 31 أكتوبر 2023: 11% المؤمن عليه و15% صاحب العمل، تتحمل الحكومة منها 2.5% للرواتب الأقل من 20,000 درهم",
                Some(GPSSA_RATES),
                Verified,
            )),
            ("gpssa-7-1999", source(
                "Federal Law No. 7 of 1999 on Pensions (GPSSA), insured before 31 Oct 2023: 5% insured, 12.5% employer, 2.5% government",
                "القانون الاتحادي رقم 7 لسنة 1999 في شأن المعاشات (الهيئة العامة للمعاشات)، المؤمن عليه قبل 31 أكتوبر 2023: 5% المؤمن عليه، 12.5% صاحب العمل، 2.5% الحكومة",
                Some(GPSSA_RATES),
                Verified,
            )),
            ("gpssa-limits-2023", source(
                "GPSSA, private sector, Federal Decree-Law No. 57 of 2023: contribution salary from AED 3,000 to AED 70,000",
                "الهيئة العامة للمعاشات، القطاع الخاص، المرسوم بقانون اتحادي رقم 57 لسنة 2023: راتب حساب الاشتراك من 3,000 إلى 70,000 درهم",
                Some(GPSSA_LIMITS),
                Verified,
            )),
            ("gpssa-limits-1999", source(
                "GPSSA, private sector, Federal Law No. 7 of 1999: contribution salary from AED 1,000 to AED 50,000",
                "الهيئة العامة للمعاشات، القطاع الخاص، القانون الاتحادي رقم 7 لسنة 1999: راتب حساب الاشتراك من 1,000 إلى 50,000 درهم",
                Some(GPSSA_LIMITS),
                Verified,
            )),
            ("gpssa-january", source(
                "GPSSA, private sector: the contribution salary is the contract salary of January, or of the month of joining, for the whole year",
                "الهيئة العامة للمعاشات، القطاع الخاص: راتب حساب الاشتراك هو راتب العقد في يناير، أو في شهر الالتحاق، عن السنة كلها",
                Some("https://gpssa.gov.ae/pages/en/media-center/news/gpssa-explains-how-contributions-are-calculated-accordance-applicable-law"),
                Verified,
            )),
            ("gpssa-joining", source(
                "GPSSA: the contribution of the month of joining is due in full",
                "الهيئة العامة للمعاشات: يستحق اشتراك شهر الالتحاق كاملًا",
                Some(GPSSA_PART_MONTH),
                Verified,
            )),
            ("gpssa-leaving-1999", source(
                "GPSSA, Federal Law No. 7 of 1999: no contribution for a month in which the service ends before its last day",
                "الهيئة العامة للمعاشات، القانون الاتحادي رقم 7 لسنة 1999: لا يستحق اشتراك عن شهر تنتهي الخدمة قبل آخر يوم فيه",
                Some(GPSSA_PART_MONTH),
                Verified,
            )),
            ("gpssa-leaving-2023", source(
                "GPSSA, Federal Decree-Law No. 57 of 2023: the month of leaving is due in full. The authority's own pages do not agree with each other for the private sector",
                "الهيئة العامة للمعاشات، المرسوم بقانون اتحادي رقم 57 لسنة 2023: يستحق اشتراك شهر انتهاء الخدمة كاملًا. ولا تتفق صفحات الهيئة نفسها في ذلك للقطاع الخاص",
                Some(GPSSA_PART_MONTH),
                Unverified,
            )),
            ("adpf-months", source(
                "Abu Dhabi Pension Fund: no public text found on part months and on raises within a year; counted here by days, on the salary of the month",
                "صندوق أبوظبي للمعاشات: لم يُعثر على نص منشور عن الشهر الجزئي والزيادة خلال السنة؛ ويُحسب هنا بالأيام وعلى راتب الشهر",
                None,
                Unverified,
            )),
            ("adpf-18-2023", source(
                "Abu Dhabi Law No. 18 of 2023 amending Law No. 2 of 2000 (Abu Dhabi Pension Fund), Art. 15; salary AED 6,000 to 100,000",
                "قانون رقم 18 لسنة 2023 بتعديل القانون رقم 2 لسنة 2000 (صندوق أبوظبي للمعاشات)، المادة 15؛ الراتب من 6,000 إلى 100,000 درهم",
                Some("https://abudhabi.gov.ae/-/media/sites/adgov/gazettes/2023/en/11th-edition-english-2023.ashx"),
                Verified,
            )),
            ("cr27-2024", source(
                "Cabinet Resolution No. 27 of 2024 on official holidays",
                "قرار مجلس الوزراء رقم 27 لسنة 2024 بشأن العطلات الرسمية",
                Some("https://u.ae/en/information-and-services/public-holidays-and-religious-affairs/public-holidays"),
                Verified,
            )),
            ("policy", source("Company policy, not a statutory value", "سياسة الشركة، وليست قيمة قانونية", None, Policy)),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect()
    }

    fn pension() -> BTreeMap<String, PensionScheme> {
        let set_in_january = |value: bool, src: &str| {
            rule(value, "Contribution salary set in January for the year", "راتب الاشتراك يُحدد في يناير عن السنة", src)
        };
        let joining = |value: PartMonth, src: &str| rule(value, "Contribution for the month of joining", "اشتراك شهر الالتحاق", src);
        let leaving = |value: PartMonth, src: &str| rule(value, "Contribution for the month of leaving", "اشتراك شهر انتهاء الخدمة", src);
        let gpssa = |s: &mut PensionScheme, limits: (Decimal, Decimal, &str), last_month: (PartMonth, &str)| {
            s.min_salary = rule(limits.0, "Lowest contribution salary", "الحد الأدنى لراتب الاشتراك", limits.2);
            s.max_salary = rule(limits.1, "Highest contribution salary", "الحد الأقصى لراتب الاشتراك", limits.2);
            s.salary_set_in_january = set_in_january(true, "gpssa-january");
            s.month_of_joining = joining(PartMonth::WholeMonth, "gpssa-joining");
            s.month_of_leaving = leaving(last_month.0, last_month.1);
        };
        let scheme = |name: (&str, &str), employee: Decimal, employer: Decimal, government: Decimal, share, src: &str| PensionScheme {
            name: Text::new(name.0, name.1),
            employee_rate: rule(employee, "Employee contribution", "اشتراك الموظف", src),
            employer_rate: rule(employer, "Employer contribution", "اشتراك صاحب العمل", src),
            government_rate: rule(government, "Government contribution", "مساهمة الحكومة", src),
            government_share: rule(share, "How the government share is paid", "طريقة دفع حصة الحكومة", src),
            min_salary: rule(dec!(6000), "Lowest contribution salary", "الحد الأدنى لراتب الاشتراك", src),
            max_salary: rule(dec!(100000), "Highest contribution salary", "الحد الأقصى لراتب الاشتراك", src),
            salary_set_in_january: set_in_january(false, "adpf-months"),
            month_of_joining: joining(PartMonth::ByDays, "adpf-months"),
            month_of_leaving: leaving(PartMonth::ByDays, "adpf-months"),
        };
        let mut gpssa_2023 = scheme(
            ("GPSSA, insured from 31 Oct 2023", "الهيئة العامة للمعاشات، مؤمن عليه منذ 31 أكتوبر 2023"),
            dec!(0.11),
            dec!(0.15),
            dec!(0.025),
            GovernmentShare::WithinEmployerBelow(dec!(20000)),
            "gpssa-57-2023",
        );
        gpssa(&mut gpssa_2023, (dec!(3000), dec!(70000), "gpssa-limits-2023"), (PartMonth::WholeMonth, "gpssa-leaving-2023"));
        let mut gpssa_1999 = scheme(
            ("GPSSA, insured before 31 Oct 2023", "الهيئة العامة للمعاشات، مؤمن عليه قبل 31 أكتوبر 2023"),
            dec!(0.05),
            dec!(0.125),
            dec!(0.025),
            GovernmentShare::Additional,
            "gpssa-7-1999",
        );
        gpssa(&mut gpssa_1999, (dec!(1000), dec!(50000), "gpssa-limits-1999"), (PartMonth::NotDue, "gpssa-leaving-1999"));
        let adpf_2023 = scheme(
            ("Abu Dhabi Pension Fund, member from 1 Dec 2023", "صندوق أبوظبي للمعاشات، عضو منذ 1 ديسمبر 2023"),
            dec!(0.11),
            dec!(0.15),
            dec!(0),
            GovernmentShare::None,
            "adpf-18-2023",
        );
        let adpf_2000 = scheme(
            ("Abu Dhabi Pension Fund, member before 1 Dec 2023", "صندوق أبوظبي للمعاشات، عضو قبل 1 ديسمبر 2023"),
            dec!(0.05),
            dec!(0.15),
            dec!(0),
            GovernmentShare::None,
            "adpf-18-2023",
        );
        [("gpssa_2023", gpssa_2023), ("gpssa_1999", gpssa_1999), ("adpf_2023", adpf_2023), ("adpf_2000", adpf_2000)]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect()
    }

    /// In force from 1 January 2025: 80% of the wages paid, late after 15 days (Ministerial Resolution No. 598 of 2022).
    pub fn uae_2025() -> RuleSet {
        RuleSet {
            id: "UAE-2025.01".into(),
            name: Text::new("UAE private sector, 2025", "القطاع الخاص في الإمارات، 2025"),
            effective_from: chrono::NaiveDate::from_ymd_opt(2025, 1, 1).unwrap_or_default(),
            sources: sources(),
            policy: Policy {
                day_basis: rule(DayBasis::CalendarDays, "Day basis for part months", "أساس حساب أيام الشهر الجزئي", "policy-days"),
                variance_threshold: rule(
                    dec!(0.10),
                    "Change against last month that needs a reason",
                    "التغير عن الشهر الماضي الذي يحتاج إلى سبب",
                    "policy",
                ),
            },
            hours: Hours {
                per_day: rule(dec!(8), "Normal working hours a day", "ساعات العمل العادية يوميًا", "fdl33-17"),
                per_week: rule(dec!(48), "Normal working hours a week", "ساعات العمل العادية أسبوعيًا", "fdl33-17"),
                max_overtime_per_day: rule(dec!(2), "Most overtime hours a day", "الحد الأقصى لساعات العمل الإضافي يوميًا", "fdl33-19-1"),
            },
            overtime: Overtime {
                normal_premium: rule(
                    dec!(0.25),
                    "Overtime premium on the basic hourly wage",
                    "علاوة العمل الإضافي على الأجر الأساسي للساعة",
                    "fdl33-19-2",
                ),
                night_premium: rule(
                    dec!(0.50),
                    "Premium for overtime between 22:00 and 04:00",
                    "علاوة العمل الإضافي بين 10 مساءً و4 صباحًا",
                    "fdl33-19-3",
                ),
                rest_day_premium: rule(
                    dec!(0.50),
                    "Premium on the basic wage for work on a rest day",
                    "علاوة العمل في يوم الراحة على الأجر الأساسي",
                    "fdl33-19-4",
                ),
                holiday_premium: rule(
                    dec!(0.50),
                    "Premium on the basic wage for work on a public holiday",
                    "علاوة العمل في العطلة الرسمية على الأجر الأساسي",
                    "fdl33-28-2",
                ),
                day_off_wage: rule(
                    HourlyWage::Whole,
                    "Wage for hours on a rest day or public holiday, before the premium",
                    "أجر ساعات العمل في يوم الراحة أو العطلة الرسمية قبل العلاوة",
                    "fdl33-day-off",
                ),
                hourly_divisor_days: rule(dec!(30), "Days for an hourly wage", "عدد الأيام لحساب أجر الساعة", "fdl33-67-17"),
            },
            deductions: Deductions {
                total_cap: rule(
                    dec!(0.50),
                    "Most that all deductions may take of the wage",
                    "الحد الأقصى لجميع الاستقطاعات من الأجر",
                    "fdl33-25-2",
                ),
                loan_cap: rule(
                    dec!(0.20),
                    "Most that loan and advance repayments may take",
                    "الحد الأقصى لسداد القروض والسلف",
                    "policy-loan",
                ),
                overpayment_cap: rule(
                    dec!(0.20),
                    "Most that recovering an overpayment may take",
                    "الحد الأقصى لاسترداد المبالغ المدفوعة زيادة",
                    "fdl33-25-1",
                ),
                fine_cap: rule(dec!(0.05), "Most that disciplinary fines may take", "الحد الأقصى للجزاءات التأديبية", "fdl33-25-1"),
                court_cap: rule(dec!(0.25), "Most that a court debt may take", "الحد الأقصى لدين بحكم قضائي", "fdl33-25-1"),
                damage_days_cap: rule(
                    dec!(5),
                    "Most days' wage for damage in a month",
                    "الحد الأقصى لأجر أيام التعويض عن الأضرار شهريًا",
                    "fdl33-25-1",
                ),
            },
            gratuity: Gratuity {
                first_band_years: rule(dec!(5), "Years at the first rate", "سنوات الشريحة الأولى", "fdl33-51"),
                days_first_band: rule(
                    dec!(21),
                    "Days of basic wage per year, first five years",
                    "أيام الأجر الأساسي عن كل سنة من السنوات الخمس الأولى",
                    "fdl33-51",
                ),
                days_after: rule(
                    dec!(30),
                    "Days of basic wage per year after five years",
                    "أيام الأجر الأساسي عن كل سنة بعد خمس سنوات",
                    "fdl33-51",
                ),
                min_service_days: rule(365, "Continuous service needed for a gratuity", "مدة الخدمة المتصلة اللازمة للمكافأة", "fdl33-51"),
                cap_months_basic: rule(dec!(24), "Cap: months of basic wage", "الحد الأقصى: أشهر من الأجر الأساسي", "fdl33-51-6"),
                daily_divisor: rule(DailyDivisor::Thirty, "Daily basic wage", "الأجر الأساسي اليومي", "fdl33-67"),
                days_per_year: rule(dec!(365), "Days of service in a year", "أيام الخدمة في السنة", "fdl33-67"),
                nationals_excluded: rule(
                    true,
                    "UAE nationals receive a pension instead",
                    "يحصل المواطنون على معاش تقاعدي بدلًا منها",
                    "fdl33-51",
                ),
                debts_recovered: rule(
                    true,
                    "Debts of a leaver come out of the final settlement",
                    "تُسترد ديون المغادر من التسوية النهائية",
                    "fdl33-51-7",
                ),
            },
            annual_leave: AnnualLeave {
                first_year_min_months: rule(6, "Months before leave builds up", "الأشهر قبل استحقاق الإجازة", "fdl33-29"),
                first_year_days_per_month: rule(dec!(2), "Days a month in the first year", "أيام في الشهر خلال السنة الأولى", "fdl33-29"),
                days_per_year: rule(dec!(30), "Days a year after the first year", "أيام في السنة بعد السنة الأولى", "fdl33-29"),
                counts_days_off: rule(
                    true,
                    "Rest days and public holidays inside the leave count as leave",
                    "تُحتسب أيام الراحة والعطلات الرسمية ضمن الإجازة",
                    "fdl33-29-7",
                ),
                encashment_divisor: rule(
                    dec!(30),
                    "Days for the daily basic wage of unused leave",
                    "عدد الأيام لحساب الأجر اليومي للإجازة غير المستخدمة",
                    "fdl33-29-9",
                ),
            },
            sick_leave: SickLeave {
                full_pay_days: rule(15, "Sick days at full pay", "أيام الإجازة المرضية بأجر كامل", "fdl33-31"),
                half_pay_days: rule(30, "Sick days at half pay", "أيام الإجازة المرضية بنصف أجر", "fdl33-31"),
                unpaid_days: rule(45, "Sick days without pay", "أيام الإجازة المرضية بدون أجر", "fdl33-31"),
                paid_in_probation: rule(false, "Sick leave paid during probation", "الإجازة المرضية مدفوعة خلال فترة التجربة", "fdl33-31"),
            },
            maternity: Maternity {
                full_pay_days: rule(45, "Maternity days at full pay", "أيام إجازة الوضع بأجر كامل", "fdl33-30"),
                half_pay_days: rule(15, "Maternity days at half pay", "أيام إجازة الوضع بنصف أجر", "fdl33-30"),
                extra_unpaid_days: rule(
                    45,
                    "Further unpaid days if mother or child is ill",
                    "أيام إضافية بدون أجر عند مرض الأم أو المولود",
                    "fdl33-30",
                ),
            },
            other_leave: OtherLeave {
                parental_working_days: rule(5, "Parental leave, working days", "إجازة الوالدية، أيام عمل", "fdl33-32"),
                bereavement_spouse_days: rule(5, "Bereavement, spouse", "إجازة الحداد، الزوج أو الزوجة", "fdl33-32"),
                bereavement_relative_days: rule(
                    3,
                    "Bereavement, parent, child, sibling, grandparent or grandchild",
                    "إجازة الحداد، الوالدان أو الأبناء أو الإخوة أو الأجداد أو الأحفاد",
                    "fdl33-32",
                ),
                study_days: rule(10, "Study leave, working days a year", "إجازة الدراسة، أيام عمل في السنة", "fdl33-32"),
                study_service_years: rule(2, "Years of service before study leave", "سنوات الخدمة قبل استحقاق إجازة الدراسة", "fdl33-32"),
            },
            pension: pension(),
            wps: Wps {
                due_day: rule(1, "Day of the next month when salaries are due", "يوم الشهر التالي الذي تستحق فيه الرواتب", "mr598-2022"),
                grace_days: rule(15, "Days before a salary counts as late", "الأيام قبل اعتبار الراتب متأخرًا", "mr598-2022"),
                min_paid_share: rule(
                    dec!(0.80),
                    "Share of salaries that must be paid on time",
                    "نسبة الرواتب الواجب دفعها في موعدها",
                    "mr598-2022",
                ),
                final_dues_days: rule(14, "Days to pay final dues", "الأيام لدفع المستحقات النهائية", "fdl33-53"),
            },
            index: OnceLock::new(),
        }
    }

    /// In force from 1 June 2026: due on the 1st, no grace period, 85% on time (Ministerial Resolution No. 340 of 2026).
    pub fn uae_2026() -> RuleSet {
        let mut set = uae_2025();
        set.id = "UAE-2026.06".into();
        set.name = Text::new("UAE private sector, from June 2026", "القطاع الخاص في الإمارات، منذ يونيو 2026");
        set.effective_from = chrono::NaiveDate::from_ymd_opt(2026, 6, 1).unwrap_or_default();
        set.wps.due_day = rule(1, "Day of the next month when salaries are due", "يوم الشهر التالي الذي تستحق فيه الرواتب", "mr340-2026");
        set.wps.grace_days = rule(0, "Days before a salary counts as late", "الأيام قبل اعتبار الراتب متأخرًا", "mr340-2026");
        set.wps.min_paid_share =
            rule(dec!(0.85), "Share of salaries that must be paid on time", "نسبة الرواتب الواجب دفعها في موعدها", "mr340-2026");
        set.index = OnceLock::new();
        set
    }

    pub fn all() -> Vec<RuleSet> {
        vec![uae_2025(), uae_2026()]
    }
}

/// The set in force for a period: the latest one that started on or before its last day.
pub fn in_force(sets: &[RuleSet], period: crate::Period) -> Option<&RuleSet> {
    sets.iter().filter(|s| s.effective_from <= period.end()).max_by_key(|s| s.effective_from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_rule_has_a_source_and_a_label_in_both_languages() {
        for set in defaults::all() {
            assert_eq!(set.missing_sources(), Vec::<String>::new());
            let all = set.all();
            assert!(all.len() > 40, "{} rules", all.len());
            for rule in all {
                assert!(!rule.label.en.is_empty() && !rule.label.ar.is_empty(), "{}", rule.path);
                assert!(rule.label.ar.chars().any(|c| ('\u{0600}'..='\u{06FF}').contains(&c)), "{}", rule.path);
            }
        }
    }

    #[test]
    fn rules_are_found_by_path_and_survive_json() {
        let set = defaults::uae_2026();
        let premium = set.cite("overtime.normal_premium").unwrap();
        assert_eq!(premium.value, "0.25");
        assert_eq!(premium.source.status, Verification::Verified);
        assert_eq!(set.cite("pension.gpssa_2023.employee_rate").unwrap().value, "0.11");
        assert_eq!(set.cite("wps.min_paid_share").unwrap().value, "0.85");
        let back: RuleSet = serde_json::from_str(&serde_json::to_string(&set).unwrap()).unwrap();
        assert_eq!(back, set);
        assert_eq!(back.cite("gratuity.days_first_band").unwrap().value, "21");
    }

    #[test]
    fn every_value_reads_in_words_in_both_languages() {
        let set = defaults::uae_2026();
        let words = |path: &str| {
            let rule = set.cite(path).unwrap();
            (rule.value_text.en, rule.value_text.ar)
        };
        let pair = |en: &str, ar: &str| (en.to_owned(), ar.to_owned());
        assert_eq!(words("overtime.normal_premium"), pair("25%", "25%"));
        assert_eq!(words("pension.gpssa_1999.government_rate"), pair("2.5%", "2.5%"));
        assert_eq!(words("wps.min_paid_share"), pair("85%", "85%"));
        assert_eq!(words("sick_leave.full_pay_days"), pair("15 days", "15 يومًا"));
        assert_eq!(words("other_leave.bereavement_relative_days"), pair("3 days", "3 أيام"));
        assert_eq!(words("annual_leave.first_year_days_per_month"), pair("2 days", "يومان"));
        assert_eq!(words("gratuity.min_service_days"), pair("365 days", "365 يومًا"));
        assert_eq!(words("wps.grace_days"), pair("0 days", "0 يوم"));
        assert_eq!(words("hours.per_day"), pair("8 hours", "8 ساعات"));
        assert_eq!(words("hours.per_week"), pair("48 hours", "48 ساعة"));
        assert_eq!(words("hours.max_overtime_per_day"), pair("2 hours", "ساعتان"));
        assert_eq!(words("annual_leave.first_year_min_months"), pair("6 months", "6 أشهر"));
        assert_eq!(words("gratuity.cap_months_basic"), pair("24 months", "24 شهرًا"));
        assert_eq!(words("gratuity.first_band_years"), pair("5 years", "5 سنوات"));
        assert_eq!(words("pension.gpssa_2023.min_salary"), pair("AED 3,000", "3,000 درهم"));
        assert_eq!(words("pension.adpf_2023.max_salary"), pair("AED 100,000", "100,000 درهم"));
        assert_eq!(words("wps.due_day"), pair("Day 1", "اليوم 1"));
        assert_eq!(words("gratuity.nationals_excluded"), pair("Yes", "نعم"));
        assert_eq!(words("sick_leave.paid_in_probation"), pair("No", "لا"));
        assert_eq!(words("gratuity.daily_divisor"), pair("Basic ÷ 30", "الأساسي ÷ 30"));
        assert_eq!(words("policy.day_basis").0, "Calendar days of the month");
        assert!(words("pension.gpssa_2023.government_share").0.contains("below AED 20,000"));
        assert_eq!(words("pension.adpf_2023.government_share"), pair("None", "لا توجد"));
        // Every rule of both sets reads as more than its raw value, and in Arabic as Arabic where there are words.
        for set in defaults::all() {
            for rule in set.all() {
                assert_ne!(rule.value_text.en, rule.value, "{}: no words for the value", rule.path);
                assert!(!rule.value_text.ar.is_empty(), "{}", rule.path);
                let words_in_english = rule.value_text.en.chars().any(char::is_alphabetic);
                let words_in_arabic = rule.value_text.ar.chars().any(|c| ('\u{0600}'..='\u{06FF}').contains(&c));
                assert_eq!(words_in_english, words_in_arabic, "{}: {:?}", rule.path, rule.value_text);
            }
        }
        // An explanation saved before the words were added still reads.
        let old = r#"{"path":"hours.per_day","set":"UAE-2025.01","label":{"en":"a","ar":"ب"},"value":"8",
                      "source":{"en":"s","ar":"م","status":"verified"}}"#;
        let old: RuleRef = serde_json::from_str(old).unwrap();
        assert_eq!(old.value_text, Text::default());
    }

    #[test]
    fn the_set_in_force_follows_the_effective_date() {
        let sets = defaults::all();
        let may = crate::Period::new(2026, 5).unwrap();
        let june = crate::Period::new(2026, 6).unwrap();
        assert_eq!(in_force(&sets, may).unwrap().id, "UAE-2025.01");
        assert_eq!(in_force(&sets, june).unwrap().id, "UAE-2026.06");
        assert!(in_force(&sets, crate::Period::new(2024, 12).unwrap()).is_none());
    }
}
