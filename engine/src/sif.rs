//! The Salary Information File of the UAE Wage Protection System (WPS).
//!
//! Format as in the Central Bank's "UAEWPS Corporate Responsibility Guide" (V2015-01), reproduced by the banks:
//! comma separated, one `EDR` line per employee, an `EVP` line after it when there is variable pay, and exactly one
//! `SCR` control line at the end. The name is the 13-digit employer id, then YYMMDDHHMMSS, then `.SIF`.
//!
//! ```text
//! EDR,<person id 14>,<agent routing 9>,<IBAN 23>,<start YYYY-MM-DD>,<end YYYY-MM-DD>,<days>,<fixed>,<variable>,<unpaid leave days>
//! EVP,<person id>,<agent routing>,<housing>,<conveyance>,<medical>,<annual passage>,<overtime>,<other>,<leave encashment>
//! SCR,<employer id 13>,<bank routing 9>,<created YYYY-MM-DD>,<HHMM>,<salary month MMYYYY>,<EDR count>,<total>,AED,<reference>
//! ```

use crate::{ids, money, payslip::Evp, period::Period, period::span, t, text::Text};
use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, str::FromStr};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Employer {
    /// MOHRE establishment number, 13 digits.
    pub establishment_id: String,
    /// Routing code of the employer's bank, 9 digits.
    pub routing_code: String,
    pub reference: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub person_id: String,
    pub routing_code: String,
    pub iban: String,
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub fixed: Decimal,
    pub variable: Decimal,
    pub unpaid_days: u32,
    pub evp: Evp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Sif {
    pub file_name: String,
    pub content: String,
    pub total: Decimal,
    pub records: usize,
}

fn amount(d: Decimal) -> String {
    format!("{:.2}", money::fils(d))
}

/// The file for one employer and one month. Amounts are written with two decimals and no separators.
pub fn build(employer: &Employer, created: NaiveDateTime, period: Period, records: &[Record]) -> Sif {
    let mut lines = Vec::with_capacity(records.len() * 2 + 1);
    let mut total = Decimal::ZERO;
    for r in records {
        total += money::fils(r.fixed) + money::fils(r.variable);
        lines.push(format!(
            "EDR,{},{},{},{},{},{},{},{},{}",
            r.person_id,
            r.routing_code,
            r.iban,
            r.from.format("%Y-%m-%d"),
            r.to.format("%Y-%m-%d"),
            span(r.from, r.to),
            amount(r.fixed),
            amount(r.variable),
            r.unpaid_days
        ));
        if r.variable > Decimal::ZERO {
            let e = &r.evp;
            lines.push(format!(
                "EVP,{},{},{},{},{},{},{},{},{}",
                r.person_id,
                r.routing_code,
                amount(e.housing),
                amount(e.conveyance),
                amount(e.medical),
                amount(e.passage),
                amount(e.overtime),
                amount(e.other),
                amount(e.leave_encashment)
            ));
        }
    }
    let reference: String = employer.reference.chars().filter(|c| *c != ',').take(35).collect();
    lines.push(format!(
        "SCR,{},{},{},{},{},{},{},AED,{}",
        employer.establishment_id,
        employer.routing_code,
        created.format("%Y-%m-%d"),
        created.format("%H%M"),
        period.mmyyyy(),
        records.len(),
        amount(total),
        reference
    ));
    let mut content = lines.join("\r\n");
    content.push_str("\r\n");
    Sif {
        file_name: format!("{}{}.SIF", employer.establishment_id, created.format("%y%m%d%H%M%S")),
        content,
        total,
        records: records.len(),
    }
}

/// One problem in one field of one line.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct FieldIssue {
    /// 1-based line number, 0 for the file name.
    pub line: usize,
    pub record: String,
    pub field: String,
    pub value: String,
    pub message: Text,
}

fn issue(line: usize, record: &str, field: &str, value: &str, message: Text) -> FieldIssue {
    FieldIssue { line, record: record.into(), field: field.into(), value: value.into(), message }
}

fn is_amount(s: &str) -> bool {
    let Some((int, frac)) = s.split_once('.') else { return false };
    !int.is_empty() && frac.len() == 2 && int.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit())
}

fn date(s: &str) -> Option<NaiveDate> {
    (s.len() == 10).then(|| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()).flatten()
}

/// Checks a file field by field, the way the bank's gateway would before it accepts it. Empty means valid.
pub fn validate(file_name: &str, content: &str) -> Vec<FieldIssue> {
    let mut found = Vec::new();
    let lines: Vec<&str> = content.split('\n').map(|l| l.trim_end_matches('\r')).filter(|l| !l.is_empty()).collect();

    // The name: 13 digits, 12 digits of date and time, ".SIF".
    let stem = file_name.strip_suffix(".SIF").or_else(|| file_name.strip_suffix(".sif"));
    let name_parts = stem.filter(|s| s.len() == 25 && s.bytes().all(|b| b.is_ascii_digit())).map(|s| (&s[..13], &s[13..]));
    if name_parts.is_none() {
        found.push(issue(
            0,
            "name",
            "file name",
            file_name,
            t!(
                "The name must be the 13-digit employer id, YYMMDDHHMMSS and .SIF.",
                "يجب أن يتكون الاسم من رقم صاحب العمل (13 رقمًا) ثم YYMMDDHHMMSS ثم ‎.SIF."
            ),
        ));
    }

    let mut edr_count = 0usize;
    let mut sum = Decimal::ZERO;
    let mut months = BTreeSet::new();
    let mut people = BTreeSet::new();
    let mut last_edr: Option<(String, Decimal)> = None;
    let mut scr_seen = 0usize;
    for (i, raw) in lines.iter().enumerate() {
        let n = i + 1;
        let f: Vec<&str> = raw.split(',').collect();
        let kind = f.first().copied().unwrap_or_default();
        if scr_seen > 0 {
            found.push(issue(
                n,
                kind,
                "record",
                kind,
                t!("Nothing may follow the SCR control line.", "لا يجوز أن يأتي شيء بعد سطر التحكم SCR."),
            ));
        }
        if f.len() != 10 {
            found.push(issue(
                n,
                kind,
                "fields",
                &f.len().to_string(),
                Text::new(
                    format!("A {kind} line has 10 fields, this one has {}.", f.len()),
                    format!("يحتوي سطر {kind} على 10 حقول، وهذا يحتوي على {}.", f.len()),
                ),
            ));
            continue;
        }
        match kind {
            "EDR" => {
                edr_count += 1;
                if !ids::person_id_valid(f[1]) {
                    found.push(issue(
                        n,
                        kind,
                        "employee id",
                        f[1],
                        t!("The MOHRE person id has 14 digits.", "رقم الشخص لدى الوزارة مكون من 14 رقمًا."),
                    ));
                }
                if !people.insert(f[1].to_owned()) {
                    found.push(issue(n, kind, "employee id", f[1], t!("This employee is in the file twice.", "هذا الموظف مكرر في الملف.")));
                }
                if !ids::routing_code_valid(f[2]) {
                    found.push(issue(
                        n,
                        kind,
                        "agent id",
                        f[2],
                        t!("The routing code of the bank has 9 digits.", "رمز التوجيه للبنك مكون من 9 أرقام."),
                    ));
                }
                if !ids::iban_valid(f[3]) {
                    found.push(issue(
                        n,
                        kind,
                        "account",
                        f[3],
                        t!(
                            "Not a valid UAE IBAN: 23 characters and the check digits must match.",
                            "ليس رقم آيبان إماراتيًا صحيحًا: 23 خانة ويجب أن تتطابق خانات التحقق."
                        ),
                    ));
                }
                let (start, end) = (date(f[4]), date(f[5]));
                if start.is_none() {
                    found.push(issue(n, kind, "pay start date", f[4], t!("A date as YYYY-MM-DD.", "تاريخ بصيغة YYYY-MM-DD.")));
                }
                if end.is_none() {
                    found.push(issue(n, kind, "pay end date", f[5], t!("A date as YYYY-MM-DD.", "تاريخ بصيغة YYYY-MM-DD.")));
                }
                let mut days_in_period = None;
                if let (Some(s), Some(e)) = (start, end) {
                    if e < s || Period::of(s) != Period::of(e) {
                        found.push(issue(
                            n,
                            kind,
                            "pay end date",
                            f[5],
                            t!(
                                "Start and end must be in the same month, the end not before the start.",
                                "يجب أن تكون البداية والنهاية في الشهر نفسه، والنهاية ليست قبل البداية."
                            ),
                        ));
                    } else {
                        months.insert(Period::of(s));
                        days_in_period = Some(span(s, e));
                    }
                }
                let days = f[6].parse::<u32>().ok();
                match (days, days_in_period) {
                    (None, _) => found.push(issue(n, kind, "days", f[6], t!("A whole number of days.", "عدد صحيح من الأيام."))),
                    (Some(d), Some(expected)) if d != expected => found.push(issue(
                        n,
                        kind,
                        "days",
                        f[6],
                        Text::new(format!("The period has {expected} days."), format!("الفترة تحتوي على {expected} يومًا.")),
                    )),
                    _ => {}
                }
                let mut pay = Decimal::ZERO;
                let mut variable = Decimal::ZERO;
                for (idx, field) in [(7, "fixed income"), (8, "variable income")] {
                    if !is_amount(f[idx]) {
                        found.push(issue(
                            n,
                            kind,
                            field,
                            f[idx],
                            t!(
                                "An amount with two decimals, no commas, not negative: 1200.00",
                                "مبلغ بخانتين عشريتين دون فواصل وليس سالبًا: 1200.00"
                            ),
                        ));
                    } else if let Ok(v) = Decimal::from_str(f[idx]) {
                        pay += v;
                        if idx == 8 {
                            variable = v;
                        }
                    }
                }
                sum += pay;
                match f[9].parse::<u32>() {
                    Ok(leave) if days.is_some_and(|d| leave > d) => found.push(issue(
                        n,
                        kind,
                        "leave days",
                        f[9],
                        t!("More unpaid leave days than days in the period.", "أيام الإجازة بدون أجر أكثر من أيام الفترة."),
                    )),
                    Ok(_) => {}
                    Err(_) => found.push(issue(
                        n,
                        kind,
                        "leave days",
                        f[9],
                        t!("A whole number of days, 0 if none.", "عدد صحيح من الأيام، 0 إن لم توجد."),
                    )),
                }
                if let Some((person, expected)) = last_edr.take()
                    && expected > Decimal::ZERO
                {
                    found.push(issue(
                        n - 1,
                        "EDR",
                        "variable income",
                        &person,
                        t!("Variable income needs an EVP line right after the EDR.", "يحتاج الدخل المتغير إلى سطر EVP بعد سطر EDR مباشرة."),
                    ));
                }
                last_edr = Some((f[1].to_owned(), variable));
            }
            "EVP" => {
                let Some((person, expected)) = last_edr.take() else {
                    found.push(issue(
                        n,
                        kind,
                        "record",
                        kind,
                        t!("An EVP line must follow its EDR line.", "يجب أن يلي سطر EVP سطر EDR الخاص به."),
                    ));
                    continue;
                };
                if f[1] != person {
                    found.push(issue(
                        n,
                        kind,
                        "employee id",
                        f[1],
                        t!("Not the employee of the EDR line above.", "ليس موظف سطر EDR السابق."),
                    ));
                }
                let mut parts = Decimal::ZERO;
                for (idx, field) in
                    (3..10).zip(["housing", "conveyance", "medical", "annual passage", "overtime", "other", "leave encashment"])
                {
                    if !is_amount(f[idx]) {
                        found.push(issue(n, kind, field, f[idx], t!("An amount with two decimals: 0.00", "مبلغ بخانتين عشريتين: 0.00")));
                    } else if let Ok(v) = Decimal::from_str(f[idx]) {
                        parts += v;
                    }
                }
                if parts != expected {
                    found.push(issue(
                        n,
                        kind,
                        "total",
                        &money::aed(parts),
                        Text::new(
                            format!("The parts add up to {}, the EDR says {}.", money::aed(parts), money::aed(expected)),
                            format!("مجموع البنود {}، وسطر EDR يذكر {}.", money::aed(parts), money::aed(expected)),
                        ),
                    ));
                }
            }
            "SCR" => {
                scr_seen += 1;
                if let Some((person, expected)) = last_edr.take()
                    && expected > Decimal::ZERO
                {
                    found.push(issue(
                        n - 1,
                        "EDR",
                        "variable income",
                        &person,
                        t!("Variable income needs an EVP line right after the EDR.", "يحتاج الدخل المتغير إلى سطر EVP بعد سطر EDR مباشرة."),
                    ));
                }
                if !ids::establishment_id_valid(f[1]) {
                    found.push(issue(
                        n,
                        kind,
                        "employer id",
                        f[1],
                        t!("The MOHRE establishment number has 13 digits.", "رقم المنشأة لدى الوزارة مكون من 13 رقمًا."),
                    ));
                }
                if let Some((id, _)) = name_parts
                    && id != f[1]
                {
                    found.push(issue(
                        0,
                        "name",
                        "file name",
                        file_name,
                        t!("The file name starts with another employer id.", "يبدأ اسم الملف برقم صاحب عمل مختلف."),
                    ));
                }
                if !ids::routing_code_valid(f[2]) {
                    found.push(issue(
                        n,
                        kind,
                        "bank code",
                        f[2],
                        t!("The routing code of the employer's bank has 9 digits.", "رمز التوجيه لبنك صاحب العمل مكون من 9 أرقام."),
                    ));
                }
                let created = date(f[3]);
                if created.is_none() {
                    found.push(issue(n, kind, "creation date", f[3], t!("A date as YYYY-MM-DD.", "تاريخ بصيغة YYYY-MM-DD.")));
                }
                let time = (f[4].len() == 4).then(|| NaiveTime::parse_from_str(f[4], "%H%M").ok()).flatten();
                if time.is_none() {
                    found.push(issue(n, kind, "creation time", f[4], t!("A time as HHMM.", "وقت بصيغة HHMM.")));
                }
                if let (Some(d), Some(tm), Some((_, stamp))) = (created, time, name_parts)
                    && stamp[..10] != format!("{}{}", d.format("%y%m%d"), tm.format("%H%M"))
                {
                    found.push(issue(
                        0,
                        "name",
                        "file name",
                        file_name,
                        t!("The date and time in the name differ from the SCR line.", "يختلف التاريخ والوقت في الاسم عن سطر SCR."),
                    ));
                }
                let month = (f[5].len() == 6).then(|| Period::new(f[5][2..].parse().ok()?, f[5][..2].parse().ok()?)).flatten();
                match month {
                    None => found.push(issue(n, kind, "salary month", f[5], t!("The month as MMYYYY.", "الشهر بصيغة MMYYYY."))),
                    Some(m) if months.iter().any(|x| *x != m) => found.push(issue(
                        n,
                        kind,
                        "salary month",
                        f[5],
                        t!("Some EDR lines are for another month.", "بعض أسطر EDR تخص شهرًا آخر."),
                    )),
                    _ => {}
                }
                if f[6].parse::<usize>().ok() != Some(edr_count) {
                    found.push(issue(
                        n,
                        kind,
                        "record count",
                        f[6],
                        Text::new(format!("The file has {edr_count} EDR lines."), format!("يحتوي الملف على {edr_count} من أسطر EDR.")),
                    ));
                }
                if !is_amount(f[7]) {
                    found.push(issue(n, kind, "total salary", f[7], t!("An amount with two decimals.", "مبلغ بخانتين عشريتين.")));
                } else if Decimal::from_str(f[7]).ok() != Some(sum) {
                    found.push(issue(
                        n,
                        kind,
                        "total salary",
                        f[7],
                        Text::new(format!("The EDR lines add up to {}.", amount(sum)), format!("مجموع أسطر EDR هو {}.", amount(sum))),
                    ));
                }
                if f[8] != "AED" {
                    found.push(issue(n, kind, "currency", f[8], t!("The currency is AED.", "العملة هي AED.")));
                }
                if f[9].chars().count() > 35 {
                    found.push(issue(n, kind, "reference", f[9], t!("At most 35 characters.", "35 حرفًا كحد أقصى.")));
                }
            }
            other => {
                found.push(issue(n, other, "record", other, t!("A line starts with EDR, EVP or SCR.", "يبدأ السطر بـ EDR أو EVP أو SCR.")))
            }
        }
    }
    if scr_seen == 0 {
        found.push(issue(
            lines.len(),
            "SCR",
            "record",
            "",
            t!("The SCR control line is missing at the end.", "سطر التحكم SCR مفقود في النهاية."),
        ));
    }
    if scr_seen > 1 {
        found.push(issue(lines.len(), "SCR", "record", "", t!("A file has exactly one SCR line.", "يحتوي الملف على سطر SCR واحد فقط.")));
    }
    if edr_count == 0 {
        found.push(issue(1, "EDR", "record", "", t!("The file has no employee.", "لا يحتوي الملف على أي موظف.")));
    }
    found
}

/// One line of the bank's answer: paid or not, and when.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Confirmation {
    pub person_id: String,
    pub amount: Decimal,
    pub paid: bool,
    pub value_date: NaiveDate,
    pub reference: String,
}

const CONFIRMATION_HEADER: &str = "person_id,iban,amount,status,value_date,bank_reference";

/// A bank's answer to a file, made up for the demo: every salary paid on `value_date`, except `rejected`.
pub fn simulate_confirmation(content: &str, value_date: NaiveDate, rejected: &[String]) -> String {
    let mut out = vec![CONFIRMATION_HEADER.to_owned()];
    for (i, line) in content.lines().filter(|l| l.starts_with("EDR,")).enumerate() {
        let f: Vec<&str> = line.split(',').collect();
        if f.len() < 9 {
            continue;
        }
        let total = Decimal::from_str(f[7]).unwrap_or_default() + Decimal::from_str(f[8]).unwrap_or_default();
        let status = if rejected.iter().any(|r| r == f[1]) { "REJECTED" } else { "PAID" };
        out.push(format!(
            "{},{},{},{status},{},WPS{}{:05}",
            f[1],
            f[3],
            amount(total),
            value_date.format("%Y-%m-%d"),
            value_date.format("%y%m%d"),
            i + 1
        ));
    }
    out.join("\n") + "\n"
}

/// Reads a bank confirmation. Every bad row is reported; nothing is returned if any row is bad.
pub fn parse_confirmation(text: &str) -> Result<Vec<Confirmation>, Vec<FieldIssue>> {
    let mut rows = Vec::new();
    let mut problems = Vec::new();
    let mut lines = text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty());
    match lines.next() {
        Some((_, header)) if header.trim() == CONFIRMATION_HEADER => {}
        Some((_, header)) => problems.push(issue(
            1,
            "header",
            "header",
            header,
            Text::new(format!("The first line must be: {CONFIRMATION_HEADER}"), format!("يجب أن يكون السطر الأول: {CONFIRMATION_HEADER}")),
        )),
        None => problems.push(issue(1, "header", "header", "", t!("The file is empty.", "الملف فارغ."))),
    }
    for (i, line) in lines {
        let n = i + 1;
        let f: Vec<&str> = line.trim().split(',').collect();
        if f.len() != 6 {
            problems.push(issue(n, "row", "fields", line, t!("A row has 6 fields.", "يحتوي الصف على 6 حقول.")));
            continue;
        }
        let paid = match f[3] {
            "PAID" => Some(true),
            "REJECTED" => Some(false),
            _ => None,
        };
        let amount = is_amount(f[2]).then(|| Decimal::from_str(f[2]).ok()).flatten();
        let value_date = date(f[4]);
        if !ids::person_id_valid(f[0]) {
            problems.push(issue(n, "row", "person_id", f[0], t!("14 digits.", "14 رقمًا.")));
        }
        if amount.is_none() {
            problems.push(issue(n, "row", "amount", f[2], t!("An amount with two decimals.", "مبلغ بخانتين عشريتين.")));
        }
        if paid.is_none() {
            problems.push(issue(n, "row", "status", f[3], t!("PAID or REJECTED.", "PAID أو REJECTED.")));
        }
        if value_date.is_none() {
            problems.push(issue(n, "row", "value_date", f[4], t!("A date as YYYY-MM-DD.", "تاريخ بصيغة YYYY-MM-DD.")));
        }
        if let (Some(amount), Some(paid), Some(value_date)) = (amount, paid, value_date) {
            rows.push(Confirmation { person_id: f[0].to_owned(), amount, paid, value_date, reference: f[5].to_owned() });
        }
    }
    if problems.is_empty() { Ok(rows) } else { Err(problems) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    pub(crate) fn sample() -> Sif {
        let d = |m, day| NaiveDate::from_ymd_opt(2026, m, day).unwrap();
        let employer = Employer {
            establishment_id: "0000001234567".into(),
            routing_code: "807100101".into(),
            reference: "Payroll December 2026".into(),
        };
        let records = vec![
            Record {
                person_id: "10024587654321".into(),
                routing_code: "807100101".into(),
                iban: ids::iban_ae("071", "0000012345678901").unwrap(),
                from: d(12, 1),
                to: d(12, 31),
                fixed: dec!(11500),
                variable: dec!(750.50),
                unpaid_days: 0,
                evp: Evp { overtime: dec!(750.50), ..Evp::default() },
            },
            Record {
                person_id: "10024587650002".into(),
                routing_code: "807200202".into(),
                iban: ids::iban_ae("072", "0000098765432109").unwrap(),
                from: d(12, 14),
                to: d(12, 31),
                fixed: dec!(5225.81),
                variable: dec!(0),
                unpaid_days: 1,
                evp: Evp::default(),
            },
        ];
        let created = NaiveDate::from_ymd_opt(2026, 12, 28).unwrap().and_hms_opt(9, 30, 15).unwrap();
        build(&employer, created, Period::new(2026, 12).unwrap(), &records)
    }

    #[test]
    fn a_built_file_is_valid() {
        let sif = sample();
        assert_eq!(sif.file_name, "0000001234567261228093015.SIF");
        assert_eq!(sif.total, dec!(17476.31));
        assert_eq!(validate(&sif.file_name, &sif.content), vec![]);
        let lines: Vec<&str> = sif.content.lines().collect();
        assert_eq!(lines.len(), 4);
        assert!(lines[1].starts_with("EVP,10024587654321,807100101,0.00,0.00,0.00,0.00,750.50,0.00,0.00"));
        assert_eq!(lines[3], "SCR,0000001234567,807100101,2026-12-28,0930,122026,2,17476.31,AED,Payroll December 2026");
    }

    fn broken(from: &str, to: &str) -> Vec<FieldIssue> {
        let sif = sample();
        validate(&sif.file_name, &sif.content.replacen(from, to, 1))
    }

    #[test]
    fn every_field_is_checked() {
        let fields = |issues: Vec<FieldIssue>| issues.into_iter().map(|i| i.field).collect::<Vec<_>>();
        // The EVP line below it then names another employee, so that is reported too.
        assert_eq!(fields(broken("EDR,10024587654321", "EDR,1002458765432")), ["employee id", "employee id"]);
        assert_eq!(fields(broken(",807200202,", ",80720020,")), ["agent id"]);
        let iban = ids::iban_ae("072", "0000098765432109").unwrap();
        let mut wrong = iban.clone();
        wrong.replace_range(10..11, if &iban[10..11] == "1" { "2" } else { "1" });
        assert_eq!(fields(broken(&iban, &wrong)), ["account"]);
        assert_eq!(fields(broken(",2026-12-14,2026-12-31,18,", ",2026-12-14,2026-12-31,19,")), ["days"]);
        assert_eq!(fields(broken(",2026-12-31,18,", ",2027-01-02,18,")), ["pay end date"]);
        assert_eq!(fields(broken(",5225.81,", ",5225.8,")), ["fixed income", "total salary"]);
        assert_eq!(fields(broken(",750.50,0.00,0.00\r\n", ",750.00,0.00,0.00\r\n")), ["total"]);
        assert_eq!(fields(broken(",122026,", ",112026,")), ["salary month"]);
        assert_eq!(fields(broken(",17476.31,AED", ",17476.30,AED")), ["total salary"]);
        assert_eq!(fields(broken(",AED,", ",USD,")), ["currency"]);
        assert_eq!(fields(broken(",2,17476.31", ",3,17476.31")), ["record count"]);
        assert_eq!(fields(broken(",0930,", ",0931,")), ["file name"]);
    }

    #[test]
    fn structure_is_checked() {
        let sif = sample();
        let without_scr: String = sif.content.lines().filter(|l| !l.starts_with("SCR")).collect::<Vec<_>>().join("\n");
        assert!(validate(&sif.file_name, &without_scr).iter().any(|i| i.record == "SCR"));
        let without_evp: String = sif.content.lines().filter(|l| !l.starts_with("EVP")).collect::<Vec<_>>().join("\n");
        assert!(validate(&sif.file_name, &without_evp).iter().any(|i| i.field == "variable income"));
        assert!(!validate("payroll.csv", &sif.content).is_empty());
    }

    #[test]
    fn the_bank_answers_and_is_read_back() {
        let sif = sample();
        let value = NaiveDate::from_ymd_opt(2026, 12, 30).unwrap();
        let answer = simulate_confirmation(&sif.content, value, &["10024587650002".into()]);
        let rows = parse_confirmation(&answer).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows[0].paid && !rows[1].paid);
        assert_eq!(rows[0].amount, dec!(12250.50));
        let bad = parse_confirmation(&answer.replace("PAID", "MAYBE")).unwrap_err();
        assert_eq!(bad[0].field, "status");
    }
}
