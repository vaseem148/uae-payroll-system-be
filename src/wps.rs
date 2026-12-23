//! WPS: one salary information file (SIF) per establishment for an approved run, checked field by field before
//! anyone can download it; the bank's confirmation read back; whether salaries reached people on time.

use crate::{
    audit,
    auth::{Caller, Role},
    error::{AppError, Result},
    payroll,
};
use axum::http::StatusCode;
use chrono::{DateTime, Days, Months, NaiveDate, NaiveDateTime, Utc};
use ratib_engine::{
    Period,
    payslip::Payslip,
    sif::{self, Employer, FieldIssue, Record},
};
use rust_decimal::Decimal;
use serde::Serialize;
use serde_json::json;
use sqlx::PgConnection;
use sqlx::PgPool;
use std::{
    collections::{HashMap, HashSet},
    str::FromStr,
};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct WpsFile {
    pub id: Uuid,
    pub run_id: Uuid,
    pub branch_id: Uuid,
    pub branch: String,
    pub branch_ar: String,
    pub establishment_id: String,
    pub file_name: String,
    /// salary: the month's file of the establishment; repayment: salaries the bank rejected, sent again.
    pub purpose: String,
    #[schema(value_type = String)]
    pub total: Decimal,
    pub records: i32,
    pub valid: bool,
    pub problems: Vec<FieldIssue>,
    pub created_at: DateTime<Utc>,
    pub confirmed_at: Option<DateTime<Utc>>,
    pub value_date: Option<NaiveDate>,
    pub paid_count: i32,
    pub rejected_count: i32,
}

pub async fn files(db: &PgPool, run: Uuid) -> Result<Vec<WpsFile>> {
    let rows = sqlx::query!(
        r#"SELECT f.id, f.run_id, f.branch_id, b.name AS branch, b.name_ar AS branch_ar, b.establishment_id, f.file_name, f.purpose,
                  f.total, f.records, f.valid, f.problems, f.created_at, f.confirmed_at, f.value_date, f.paid_count, f.rejected_count
             FROM wps_files f JOIN branches b ON b.id = f.branch_id
            WHERE f.run_id = $1 AND f.current ORDER BY f.purpose DESC, b.code, f.created_at"#,
        run
    )
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| WpsFile {
            id: r.id,
            run_id: r.run_id,
            branch_id: r.branch_id,
            branch: r.branch,
            branch_ar: r.branch_ar,
            establishment_id: r.establishment_id,
            file_name: r.file_name,
            purpose: r.purpose,
            total: r.total,
            records: r.records,
            valid: r.valid,
            problems: serde_json::from_value(r.problems).unwrap_or_default(),
            created_at: r.created_at,
            confirmed_at: r.confirmed_at,
            value_date: r.value_date,
            paid_count: r.paid_count,
            rejected_count: r.rejected_count,
        })
        .collect())
}

/// Builds and checks the files of an approved run, one per branch (establishment). Building again replaces them.
pub async fn generate(db: &PgPool, caller: &Caller, run: Uuid, created: NaiveDateTime) -> Result<Vec<WpsFile>> {
    caller.need(&[Role::Hr, Role::Finance])?;
    let mut tx = db.begin().await?;
    let r = sqlx::query!("SELECT period, status FROM payroll_runs WHERE id = $1 FOR UPDATE", run)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(AppError::not_found)?;
    if r.status != "approved" {
        return Err(if r.status == "locked" {
            AppError::locked()
        } else {
            AppError::conflict("wrong_step", "Salary files are made for an approved run, before it is marked paid.")
        });
    }
    let confirmed =
        sqlx::query_scalar!(r#"SELECT count(*) AS "n!" FROM wps_files WHERE run_id = $1 AND current AND confirmation IS NOT NULL"#, run)
            .fetch_one(&mut *tx)
            .await?;
    if confirmed > 0 {
        return Err(AppError::conflict("confirmed", "The bank confirmed a salary file of this run already; it is not made again."));
    }
    let period = Period::of(r.period);
    let slips = sqlx::query!(
        r#"SELECT e.branch_id, e.person_id, b.iban AS "iban?", b.routing_code AS "routing_code?", p.document
             FROM payslips p JOIN employees e ON e.id = p.employee_id LEFT JOIN bank_accounts b ON b.employee_id = e.id
            WHERE p.run_id = $1 AND p.net > 0 ORDER BY e.employee_no"#,
        run
    )
    .fetch_all(&mut *tx)
    .await?;
    let records = slips
        .into_iter()
        .map(|s| Ok((s.branch_id, record(s.person_id, s.iban, s.routing_code, s.document)?)))
        .collect::<Result<Vec<_>>>()?;
    write_files(&mut tx, caller, run, period, created, "salary", records).await?;
    audit::record(&mut *tx, caller, "wps.generate", "run", &run.to_string(), None, json!({ "period": period })).await?;
    tx.commit().await?;
    files(db, run).await
}

fn record(person_id: String, iban: Option<String>, routing: Option<String>, document: serde_json::Value) -> Result<Record> {
    let slip: Payslip = serde_json::from_value(document).map_err(|e| AppError::Internal(e.into()))?;
    Ok(Record {
        person_id,
        routing_code: routing.unwrap_or_default(),
        iban: iban.unwrap_or_default(),
        from: slip.from,
        to: slip.to,
        fixed: slip.fixed,
        variable: slip.variable,
        unpaid_days: slip.days.unpaid,
        evp: slip.evp,
    })
}

/// One checked file per establishment. A new file replaces the unconfirmed file of the same purpose.
async fn write_files(
    tx: &mut PgConnection,
    caller: &Caller,
    run: Uuid,
    period: Period,
    created: NaiveDateTime,
    purpose: &str,
    records: Vec<(Uuid, Record)>,
) -> Result<()> {
    let branches =
        sqlx::query!("SELECT id, code, establishment_id, bank_routing_code FROM branches ORDER BY code").fetch_all(&mut *tx).await?;
    let mut by_branch: HashMap<Uuid, Vec<Record>> = HashMap::new();
    for (branch, r) in records {
        by_branch.entry(branch).or_default().push(r);
    }
    sqlx::query!(
        "UPDATE wps_files SET current = false WHERE run_id = $1 AND purpose = $2 AND current AND confirmation IS NULL",
        run,
        purpose
    )
    .execute(&mut *tx)
    .await?;
    for b in branches {
        let Some(records) = by_branch.get(&b.id) else { continue };
        let employer = Employer {
            establishment_id: b.establishment_id,
            routing_code: b.bank_routing_code,
            reference: format!("RATIB-{}-{}{}", period, b.code, if purpose == "repayment" { "-R" } else { "" }),
        };
        // The name of a SIF is the establishment and the second it was made. When a file of the same establishment has
        // that name already (a repayment right after the salary file), this one is made a second later.
        let mut at = created;
        loop {
            let file = sif::build(&employer, at, period, records);
            let problems = sif::validate(&file.file_name, &file.content);
            let made = sqlx::query!(
                "INSERT INTO wps_files (id, run_id, branch_id, file_name, content, total, records, problems, valid, purpose, created_by)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) ON CONFLICT (file_name) DO NOTHING",
                Uuid::now_v7(),
                run,
                b.id,
                file.file_name,
                file.content,
                file.total,
                file.records as i32,
                json!(problems),
                problems.is_empty(),
                purpose,
                caller.id
            )
            .execute(&mut *tx)
            .await?;
            if made.rows_affected() == 1 {
                break;
            }
            at += chrono::Duration::seconds(1);
            if at - created > chrono::Duration::minutes(2) {
                return Err(AppError::conflict("busy", "Too many salary files were made in the last minutes. Try again."));
            }
        }
    }
    Ok(())
}

/// Salary files again for the salaries that the bank rejected, once the run is paid: after HR fixed the bank
/// account, or when the bank's problem is gone. Their confirmation is read back like the first one's.
pub async fn repay(db: &PgPool, caller: &Caller, run: Uuid, created: NaiveDateTime) -> Result<Vec<WpsFile>> {
    caller.need(&[Role::Finance])?;
    let mut tx = db.begin().await?;
    let r = sqlx::query!("SELECT period, status FROM payroll_runs WHERE id = $1 FOR UPDATE", run)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(AppError::not_found)?;
    match r.status.as_str() {
        "paid" => {}
        "locked" => return Err(AppError::locked()),
        _ => return Err(AppError::conflict("wrong_step", "Rejected salaries are paid again once the run is marked paid.")),
    }
    let slips = sqlx::query!(
        r#"SELECT e.branch_id, e.person_id, b.iban AS "iban?", b.routing_code AS "routing_code?", s.document
             FROM payslips s JOIN employees e ON e.id = s.employee_id LEFT JOIN bank_accounts b ON b.employee_id = e.id
            WHERE s.run_id = $1
              AND EXISTS (SELECT 1 FROM wps_payments p JOIN wps_files f ON f.id = p.wps_file_id
                           WHERE f.run_id = $1 AND f.current AND p.employee_id = e.id AND NOT p.paid)
              AND NOT EXISTS (SELECT 1 FROM wps_payments p JOIN wps_files f ON f.id = p.wps_file_id
                               WHERE f.run_id = $1 AND f.current AND p.employee_id = e.id AND p.paid)
            ORDER BY e.employee_no"#,
        run
    )
    .fetch_all(&mut *tx)
    .await?;
    if slips.is_empty() {
        return Err(AppError::conflict("nothing_to_repay", "Every salary of this run reached the bank: there is nothing to pay again."));
    }
    let count = slips.len();
    let period = Period::of(r.period);
    let records = slips
        .into_iter()
        .map(|s| Ok((s.branch_id, record(s.person_id, s.iban, s.routing_code, s.document)?)))
        .collect::<Result<Vec<_>>>()?;
    write_files(&mut tx, caller, run, period, created, "repayment", records).await?;
    audit::record(&mut *tx, caller, "wps.repay", "run", &run.to_string(), None, json!({ "period": period, "salaries": count })).await?;
    tx.commit().await?;
    files(db, run).await
}

pub struct Download {
    pub file_name: String,
    pub content: String,
}

/// The file, only once it passed every check.
pub async fn download(db: &PgPool, caller: &Caller, file: Uuid) -> Result<Download> {
    caller.need(&[Role::Hr, Role::Finance, Role::Auditor])?;
    let f = sqlx::query!("SELECT run_id, file_name, content, valid, current, problems FROM wps_files WHERE id = $1", file)
        .fetch_optional(db)
        .await?
        .ok_or_else(AppError::not_found)?;
    if !f.current {
        return Err(AppError::conflict(
            "wps_withdrawn",
            "This file was withdrawn when the run was reopened or its files were made again. Do not send it to the bank.",
        ));
    }
    if !f.valid {
        let problems: Vec<serde_json::Value> = serde_json::from_value(f.problems).unwrap_or_default();
        return Err(AppError::new(StatusCode::CONFLICT, "wps_invalid", "This file did not pass validation; fix the problems first.")
            .with_problems(problems));
    }
    audit::record(db, caller, "wps.download", "wps_file", &file.to_string(), None, json!({ "file_name": f.file_name, "run": f.run_id }))
        .await?;
    Ok(Download { file_name: f.file_name, content: f.content })
}

/// What the bank would send back, for the demo: everybody paid on `value_date`, except `rejected` person ids.
pub async fn simulate(db: &PgPool, caller: &Caller, file: Uuid, value_date: NaiveDate, rejected: &[String]) -> Result<String> {
    caller.need(&[Role::Finance])?;
    let f = sqlx::query!("SELECT content, records FROM wps_files WHERE id = $1 AND current", file)
        .fetch_optional(db)
        .await?
        .ok_or_else(AppError::not_found)?;
    audit::salary_read(db, caller, "wps_file", &file.to_string(), None, json!({ "salaries": f.records })).await?;
    Ok(sif::simulate_confirmation(&f.content, value_date, rejected))
}

#[derive(Serialize, ToSchema)]
pub struct Confirmed {
    pub paid: i32,
    pub rejected: i32,
    pub value_date: NaiveDate,
}

fn problem(line: usize, field: &str, value: &str, en: String, ar: String) -> FieldIssue {
    FieldIssue { line, record: "confirmation".into(), field: field.into(), value: value.into(), message: ratib_engine::Text::new(en, ar) }
}

/// What is wrong with the bank's answer, compared to what the file `asked` for (amounts by person id): one answer for
/// each salary, with its amount, on a day near `month` (salaries can be paid early). A mistyped year would show the
/// month as paid on time, or years late, in the compliance report.
fn mismatches(rows: &[sif::Confirmation], asked: &HashMap<String, Decimal>, month: NaiveDate) -> Vec<FieldIssue> {
    let mut problems = Vec::new();
    let mut answered = HashSet::new();
    let (earliest, latest) = (month - Months::new(3), month + Months::new(12));
    for (i, r) in rows.iter().enumerate() {
        let line = i + 2;
        match asked.get(&r.person_id) {
            None => problems.push(problem(
                line,
                "person_id",
                &r.person_id,
                "Not in this salary file.".into(),
                "غير موجود في ملف الرواتب هذا.".into(),
            )),
            Some(a) if *a != r.amount => {
                problems.push(problem(line, "amount", &r.amount.to_string(), format!("The file asked for {a}."), format!("طلب الملف {a}.")))
            }
            _ => {}
        }
        if !answered.insert(r.person_id.as_str()) {
            problems.push(problem(
                line,
                "person_id",
                &r.person_id,
                "This salary has an answer already, further up.".into(),
                "ورد رد على هذا الراتب في سطر سابق.".into(),
            ));
        }
        if r.value_date < earliest || r.value_date > latest {
            problems.push(problem(
                line,
                "value_date",
                &r.value_date.to_string(),
                format!("A day between {earliest} and {latest}."),
                format!("تاريخ بين {earliest} و{latest}."),
            ));
        }
    }
    for person in asked.keys().filter(|p| !answered.contains(p.as_str())) {
        problems.push(problem(0, "person_id", person, "No answer for this salary.".into(), "لا يوجد رد لهذا الراتب.".into()));
    }
    problems.sort_by(|a, b| a.line.cmp(&b.line).then_with(|| a.value.cmp(&b.value)));
    problems
}

/// Reads the bank's confirmation of a file. Every row has to match a salary of the file, with the same amount.
pub async fn confirm(db: &PgPool, caller: &Caller, file: Uuid, text: &str) -> Result<Confirmed> {
    caller.need(&[Role::Finance])?;
    let mut tx = db.begin().await?;
    let f = sqlx::query!(
        "SELECT f.content, f.confirmation, f.purpose, r.status, r.period FROM wps_files f JOIN payroll_runs r ON r.id = f.run_id
          WHERE f.id = $1 AND f.current FOR UPDATE OF r, f",
        file
    )
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(AppError::not_found)?;
    if text.len() > 2_000_000 {
        return Err(AppError::invalid("content", "The confirmation is larger than 2 MB."));
    }
    match (f.purpose.as_str(), f.status.as_str()) {
        ("salary", "approved") | ("repayment", "paid") => {}
        (_, "locked") => return Err(AppError::locked()),
        ("salary", _) => {
            return Err(AppError::conflict(
                "wrong_step",
                "A confirmation of a salary file belongs to an approved run that is not marked paid yet.",
            ));
        }
        _ => return Err(AppError::conflict("wrong_step", "A repayment file is confirmed while its run is paid and not locked.")),
    }
    if f.confirmation.is_some() {
        return Err(AppError::conflict("confirmed", "This file is confirmed already."));
    }
    let rows = sif::parse_confirmation(text).map_err(|problems| {
        AppError::invalid("content", "The confirmation has problems.").with_problems(problems.iter().map(|p| json!(p)).collect())
    })?;
    // What the file asked for, by person id.
    let mut asked: HashMap<String, Decimal> = HashMap::new();
    for line in f.content.lines().filter(|l| l.starts_with("EDR,")) {
        let x: Vec<&str> = line.split(',').collect();
        if x.len() >= 9 {
            let total = Decimal::from_str(x[7]).unwrap_or_default() + Decimal::from_str(x[8]).unwrap_or_default();
            asked.insert(x[1].to_owned(), total);
        }
    }
    let problems = mismatches(&rows, &asked, f.period);
    if !problems.is_empty() {
        return Err(AppError::invalid("content", "The confirmation does not match the file.")
            .with_problems(problems.iter().map(|p| json!(p)).collect()));
    }
    let ids: HashMap<String, Uuid> = sqlx::query!(
        "SELECT id, person_id FROM employees WHERE person_id = ANY($1)",
        &rows.iter().map(|r| r.person_id.clone()).collect::<Vec<_>>()
    )
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .map(|e| (e.person_id, e.id))
    .collect();
    let mut paid = 0;
    let mut rejected = 0;
    let mut last = NaiveDate::MIN;
    for r in &rows {
        let Some(employee) = ids.get(&r.person_id) else { continue };
        sqlx::query!(
            "INSERT INTO wps_payments (wps_file_id, employee_id, amount, paid, value_date, reference) VALUES ($1, $2, $3, $4, $5, $6)",
            file,
            employee,
            r.amount,
            r.paid,
            r.value_date,
            r.reference
        )
        .execute(&mut *tx)
        .await?;
        if r.paid {
            paid += 1
        } else {
            rejected += 1
        }
        last = last.max(r.value_date);
    }
    sqlx::query!(
        "UPDATE wps_files SET confirmation = $2, confirmed_at = now(), value_date = $3, paid_count = $4, rejected_count = $5 WHERE id = $1",
        file,
        text,
        last,
        paid,
        rejected
    )
    .execute(&mut *tx)
    .await?;
    audit::record(
        &mut *tx,
        caller,
        "wps.confirm",
        "wps_file",
        &file.to_string(),
        None,
        json!({ "paid": paid, "rejected": rejected, "value_date": last }),
    )
    .await?;
    tx.commit().await?;
    Ok(Confirmed { paid, rejected, value_date: last })
}

#[derive(Serialize, ToSchema)]
pub struct MonthCompliance {
    pub period: Period,
    pub run_id: Uuid,
    pub rule_set: String,
    /// Salaries of the month are due by this day.
    pub due_date: NaiveDate,
    pub value_date: Option<NaiveDate>,
    #[schema(value_type = String)]
    pub total: Decimal,
    #[schema(value_type = String)]
    pub on_time: Decimal,
    #[schema(value_type = String)]
    pub late: Decimal,
    #[schema(value_type = String)]
    pub unpaid: Decimal,
    /// Share of the month's salaries paid by the due date, 0 to 1.
    #[schema(value_type = String)]
    pub share_on_time: Decimal,
    #[schema(value_type = String)]
    pub min_share: Decimal,
    pub compliant: bool,
}

/// Whether each paid month met the WPS rule in force for it: the due day, the grace period, the share on time. A
/// salary that bounced and was paid again counts on the day it was paid again.
pub async fn compliance(db: &PgPool) -> Result<Vec<MonthCompliance>> {
    let mut conn = db.acquire().await?;
    let sets = payroll::rule_sets(&mut conn).await?;
    let rows = sqlx::query!(
        r#"WITH pay AS (
               SELECT f.run_id, p.employee_id,
                      max(p.amount) FILTER (WHERE f.purpose = 'salary') AS amount,
                      min(p.value_date) FILTER (WHERE p.paid) AS paid_on
                 FROM wps_files f JOIN wps_payments p ON p.wps_file_id = f.id
                WHERE f.current
                GROUP BY f.run_id, p.employee_id)
           SELECT r.id, r.period, max(pay.paid_on) AS value_date,
                  coalesce(sum(pay.amount), 0) AS "total!",
                  array_agg(coalesce(pay.amount, 0) ORDER BY pay.employee_id) AS "amounts!: Vec<Decimal>",
                  array_agg(pay.paid_on ORDER BY pay.employee_id) AS "dates!: Vec<Option<NaiveDate>>"
             FROM payroll_runs r JOIN pay ON pay.run_id = r.id
            WHERE r.status IN ('paid', 'locked')
            GROUP BY r.id, r.period ORDER BY r.period DESC"#
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut out = Vec::new();
    for r in rows {
        let period = Period::of(r.period);
        let Ok(rules) = payroll::in_force(&sets, period) else { continue };
        let due_date = due_date(&rules.wps, period);
        let (mut on_time, mut late, mut unpaid) = (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO);
        for (a, d) in r.amounts.iter().zip(r.dates.iter()) {
            match d {
                None => unpaid += a,
                Some(d) if *d <= due_date => on_time += a,
                Some(_) => late += a,
            }
        }
        let total = r.total;
        let share = if total.is_zero() { Decimal::ONE } else { on_time / total };
        let min_share = rules.wps.min_paid_share.value;
        out.push(MonthCompliance {
            period,
            run_id: r.id,
            rule_set: rules.id.clone(),
            due_date,
            value_date: r.value_date,
            total,
            on_time,
            late,
            unpaid,
            // Rounded for the reader only: 79.996% is not 80%.
            share_on_time: share.round_dp(4),
            min_share,
            compliant: share >= min_share,
        });
    }
    Ok(out)
}

/// The day by which the salaries of `period` are due: the due day of the next month, plus the grace period.
pub fn due_date(w: &ratib_engine::rules::Wps, period: Period) -> NaiveDate {
    let next = period.next();
    let base = NaiveDate::from_ymd_opt(next.year, next.month, w.due_day.value.clamp(1, 28)).unwrap_or(next.start());
    base + Days::new(u64::from(w.grace_days.value))
}
