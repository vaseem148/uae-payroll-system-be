//! A payroll run: draft → calculated → in review → approved → paid → locked.
//!
//! Each step checks the caller here, and the database checks the order of the steps and the maker-checker rule
//! again (triggers and a constraint in the migration), so a script that skips this module cannot skip the rules.

use crate::{
    audit,
    auth::{Caller, Role},
    error::{AppError, Result},
    payroll::{self, Loaded, first_day},
};
use chrono::{NaiveDate, Utc};
use ratib_engine::{
    Period, Text,
    payslip::{self, Issue, Payslip, Section, Severity},
    t,
};
use rust_decimal::Decimal;
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use std::collections::HashMap;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Draft,
    Calculated,
    InReview,
    Approved,
    Paid,
    Locked,
}

impl Status {
    pub fn parse(s: &str) -> Self {
        match s {
            "calculated" => Self::Calculated,
            "in_review" => Self::InReview,
            "approved" => Self::Approved,
            "paid" => Self::Paid,
            "locked" => Self::Locked,
            _ => Self::Draft,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct Outcome {
    /// False when nothing that the payslips depend on changed since the last calculation.
    pub changed: bool,
    pub headcount: i32,
    pub recalculated: i32,
    #[schema(value_type = String)]
    pub net: Decimal,
    pub errors: i64,
    pub warnings: i64,
}

struct RunRow {
    period: NaiveDate,
    status: Status,
    inputs_hash: Option<String>,
    stale: bool,
    calculated_by: Option<Uuid>,
    submitted_by: Option<Uuid>,
}

async fn lock_run(db: &mut PgConnection, id: Uuid) -> Result<RunRow> {
    let r = sqlx::query!(
        "SELECT period, status, inputs_hash, stale, calculated_by, submitted_by FROM payroll_runs WHERE id = $1 FOR UPDATE",
        id
    )
    .fetch_optional(&mut *db)
    .await?
    .ok_or_else(AppError::not_found)?;
    Ok(RunRow {
        period: r.period,
        status: Status::parse(&r.status),
        inputs_hash: r.inputs_hash,
        stale: r.stale,
        calculated_by: r.calculated_by,
        submitted_by: r.submitted_by,
    })
}

fn wrong_step(now: Status, wanted: &str) -> AppError {
    match now {
        Status::Locked => AppError::locked(),
        _ => AppError::conflict(
            "wrong_step",
            format!(
                "The run is {} now; {wanted}.",
                serde_json::to_value(now).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default()
            ),
        ),
    }
}

/// Opens the run of a month. The month before has to be paid first, so that months follow each other. The first run of
/// a company decides where that row starts: not later than next month.
pub async fn create(db: &PgPool, caller: &Caller, period: Period, today: NaiveDate) -> Result<Uuid> {
    caller.need(&[Role::Hr])?;
    let mut tx = db.begin().await?;
    payroll::in_force(&payroll::rule_sets(&mut tx).await?, period)?;
    let last = sqlx::query!("SELECT period, status FROM payroll_runs ORDER BY period DESC LIMIT 1").fetch_optional(&mut *tx).await?;
    if let Some(last) = last {
        let last_period = Period::of(last.period);
        if period <= last_period {
            return Err(AppError::conflict("run_exists", "There is a run for this month or a later one already."));
        }
        if period != last_period.next() {
            return Err(AppError::conflict("not_next", format!("The next run is {}.", last_period.next().label().en)));
        }
        if !matches!(Status::parse(&last.status), Status::Paid | Status::Locked) {
            return Err(AppError::conflict("previous_open", "Pay last month's run before you open the next one."));
        }
    } else if period > Period::of(today).next() {
        let latest = Period::of(today).next().label();
        return Err(AppError::invalid("period", format!("The first run is for {} at the latest.", latest.en)));
    }
    let id = Uuid::now_v7();
    sqlx::query!(
        "INSERT INTO payroll_runs (id, period, status, created_by) VALUES ($1, $2, 'draft', $3)",
        id,
        first_day(period),
        caller.id
    )
    .execute(&mut *tx)
    .await?;
    audit::record(&mut *tx, caller, "run.create", "run", &id.to_string(), None, json!({ "period": period })).await?;
    tx.commit().await?;
    Ok(id)
}

/// Issues get a fingerprint: the same issue after a recalculation keeps its acknowledgement.
fn fingerprint(employee: Option<Uuid>, issue: &Issue) -> String {
    let mut h = Sha256::new();
    h.update(employee.map(|e| e.to_string()).unwrap_or_default());
    h.update(&issue.code);
    h.update(&issue.message.en);
    hex::encode(&h.finalize()[..12])
}

/// Problems that the engine cannot see: where the salary goes.
fn bank_issues(l: &Loaded) -> Option<Issue> {
    match &l.bank {
        None => Some(Issue::error(
            "NO_BANK_ACCOUNT",
            t!("No bank account on file: the WPS file needs one.", "لا يوجد حساب بنكي: يحتاجه ملف نظام حماية الأجور."),
        )),
        Some((iban, _)) if !ratib_engine::ids::iban_valid(iban) => {
            // Finance and auditors read this too, and they see account numbers masked.
            let iban = crate::documents::mask_iban(iban);
            Some(Issue::error(
                "INVALID_IBAN",
                Text::new(format!("The IBAN {iban} fails its check digits."), format!("رقم الآيبان {iban} لا يجتاز أرقام التحقق.")),
            ))
        }
        _ => None,
    }
}

/// Calculates every payslip of the run. Idempotent: with the same inputs nothing is written again, and a payslip
/// whose own inputs did not change keeps its row.
pub async fn calculate(db: &PgPool, caller: &Caller, id: Uuid) -> Result<Outcome> {
    caller.need(&[Role::Hr])?;
    let mut tx = db.begin().await?;
    let run = lock_run(&mut tx, id).await?;
    match run.status {
        Status::Draft | Status::Calculated => {}
        Status::InReview => {
            return Err(AppError::conflict(
                "in_review",
                "The run is in review. The approver has to send it back before it is calculated again.",
            ));
        }
        other => return Err(wrong_step(other, "a run is calculated only before approval")),
    }
    let period = Period::of(run.period);
    made_by(&mut tx, run.period, caller.id).await?;
    let sets = payroll::rule_sets(&mut tx).await?;
    let rules = payroll::in_force(&sets, period)?.clone();
    let loaded = payroll::load(&mut tx, &sets, period, None).await?;

    let mut slips: Vec<(Loaded, Payslip, String)> = Vec::with_capacity(loaded.len());
    for l in loaded {
        let mut slip = payslip::calculate(&rules, &l.input);
        if let Some(issue) = bank_issues(&l) {
            slip.issues.push(issue);
        }
        // Where the money goes is part of the payslip's inputs too (its issues), though not of the engine's.
        let hash = {
            let mut h = Sha256::new();
            h.update(payroll::input_hash(&rules, &l.input));
            if let Some((iban, routing)) = &l.bank {
                h.update(iban);
                h.update(routing);
            }
            hex::encode(h.finalize())
        };
        slips.push((l, slip, hash));
    }
    let run_hash = {
        let mut h = Sha256::new();
        for (l, _, hash) in &slips {
            h.update(l.person.id.as_bytes());
            h.update(hash.as_bytes());
        }
        hex::encode(h.finalize())
    };

    let net = slips.iter().map(|(_, s, _)| s.net).sum();
    if run.status == Status::Calculated && run.inputs_hash.as_deref() == Some(run_hash.as_str()) && !run.stale {
        audit::record(&mut *tx, caller, "run.calculate", "run", &id.to_string(), None, json!({ "period": period, "changed": false }))
            .await?;
        let (errors, warnings) = count_issues(&mut tx, id).await?;
        tx.commit().await?;
        return Ok(Outcome { changed: false, headcount: slips.len() as i32, recalculated: 0, net, errors, warnings });
    }

    let existing: HashMap<Uuid, (Uuid, String)> = sqlx::query!("SELECT id, employee_id, inputs_hash FROM payslips WHERE run_id = $1", id)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .map(|r| (r.employee_id, (r.id, r.inputs_hash)))
        .collect();
    let keep: Vec<Uuid> = slips.iter().map(|(l, _, _)| l.person.id).collect();
    sqlx::query!("DELETE FROM payslips WHERE run_id = $1 AND NOT (employee_id = ANY($2))", id, &keep).execute(&mut *tx).await?;

    let mut recalculated = 0;
    for (l, slip, hash) in &slips {
        if let Some((_, old_hash)) = existing.get(&l.person.id)
            && old_hash == hash
        {
            continue;
        }
        recalculated += 1;
        if let Some((old_id, _)) = existing.get(&l.person.id) {
            sqlx::query!("DELETE FROM payslips WHERE id = $1", old_id).execute(&mut *tx).await?;
        }
        write_payslip(&mut tx, id, l.person.id, slip, hash).await?;
    }

    // Issues: replaced, but acknowledgements of the same issue survive.
    // Who acknowledged a warning, when, and why.
    type Ack = (Option<Uuid>, Option<chrono::DateTime<Utc>>, String);
    let acks: HashMap<String, Ack> = sqlx::query!(
        "SELECT fingerprint, acknowledged_by, acknowledged_at, ack_reason FROM run_issues WHERE run_id = $1 AND acknowledged_by IS NOT NULL",
        id
    )
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .map(|r| (r.fingerprint, (r.acknowledged_by, r.acknowledged_at, r.ack_reason)))
    .collect();
    sqlx::query!("DELETE FROM run_issues WHERE run_id = $1", id).execute(&mut *tx).await?;
    let mut all_issues: Vec<(Option<Uuid>, Issue)> =
        slips.iter().flat_map(|(l, s, _)| s.issues.iter().map(|i| (Some(l.person.id), i.clone()))).collect();
    if let Some(issue) = run_variance(&mut tx, period, net, &rules).await? {
        all_issues.push((None, issue));
    }
    let mut seen = std::collections::HashSet::new();
    for (employee, issue) in &all_issues {
        let fp = fingerprint(*employee, issue);
        if !seen.insert(fp.clone()) {
            continue;
        }
        let (by, at, reason) = acks.get(&fp).cloned().unwrap_or((None, None, String::new()));
        // An error cannot be acknowledged away; only warnings keep theirs.
        let (by, at, reason) = if issue.severity == Severity::Error { (None, None, String::new()) } else { (by, at, reason) };
        sqlx::query!(
            "INSERT INTO run_issues (id, run_id, employee_id, severity, code, message, reasons, fingerprint, acknowledged_by, acknowledged_at, ack_reason)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
            Uuid::now_v7(),
            id,
            *employee,
            if issue.severity == Severity::Error { "error" } else { "warning" },
            issue.code,
            json!(issue.message),
            json!(issue.reasons),
            fp,
            by,
            at,
            reason
        )
        .execute(&mut *tx)
        .await?;
    }

    let (errors, warnings) = count_issues(&mut tx, id).await?;
    sqlx::query!(
        "UPDATE payroll_runs SET status = 'calculated', rule_set_id = $2, inputs_hash = $3, stale = false,
                headcount = t.headcount, gross = t.gross, deductions = t.deductions, net = t.net, employer_cost = t.employer_cost,
                calculated_by = $4, calculated_at = clock_timestamp(), calculations = calculations + 1, version = version + 1
           FROM (SELECT count(*)::int AS headcount, coalesce(sum(gross), 0) AS gross, coalesce(sum(deductions), 0) AS deductions,
                        coalesce(sum(net), 0) AS net, coalesce(sum(employer_cost), 0) AS employer_cost
                   FROM payslips WHERE run_id = $1) t
          WHERE id = $1",
        id,
        rules.id,
        run_hash,
        caller.id
    )
    .execute(&mut *tx)
    .await?;
    audit::record(
        &mut *tx,
        caller,
        "run.calculate",
        "run",
        &id.to_string(),
        None,
        json!({ "period": period, "changed": true, "recalculated": recalculated, "headcount": slips.len(), "rule_set": rules.id }),
    )
    .await?;
    tx.commit().await?;
    Ok(Outcome { changed: true, headcount: slips.len() as i32, recalculated, net, errors, warnings })
}

/// The errors and the warnings of a run, as its page counts them.
async fn count_issues(db: &mut PgConnection, run: Uuid) -> Result<(i64, i64)> {
    let n = sqlx::query!(
        r#"SELECT count(*) FILTER (WHERE severity = 'error') AS "errors!", count(*) FILTER (WHERE severity = 'warning') AS "warnings!"
             FROM run_issues WHERE run_id = $1"#,
        run
    )
    .fetch_one(&mut *db)
    .await?;
    Ok((n.errors, n.warnings))
}

/// The whole run against last month: a warning above the threshold of the rule set.
async fn run_variance(db: &mut PgConnection, period: Period, net: Decimal, rules: &ratib_engine::RuleSet) -> Result<Option<Issue>> {
    let last = sqlx::query!("SELECT net, headcount FROM payroll_runs WHERE period = $1", first_day(period.prev()))
        .fetch_optional(&mut *db)
        .await?;
    let Some(last) = last else { return Ok(None) };
    if last.net <= Decimal::ZERO {
        return Ok(None);
    }
    let change = (net - last.net) / last.net;
    let threshold = rules.policy.variance_threshold.value;
    if change.abs() <= threshold {
        return Ok(None);
    }
    // One decimal of a percent.
    let pct = ratib_engine::money::pct(change.round_dp(3));
    let month = period.prev().label();
    Ok(Some(Issue::warning(
        "RUN_VARIANCE",
        Text::new(
            format!("Total net pay {} against {} ({pct}).", ratib_engine::money::aed(net), month.en),
            format!("إجمالي صافي الرواتب {} مقابل {} ({pct}).", ratib_engine::money::aed(net), month.ar),
        ),
    )))
}

async fn write_payslip(db: &mut PgConnection, run: Uuid, employee: Uuid, slip: &Payslip, hash: &str) -> Result<Uuid> {
    let id = Uuid::now_v7();
    let document = serde_json::to_value(slip).map_err(|e| AppError::Internal(e.into()))?;
    sqlx::query!(
        "INSERT INTO payslips (id, run_id, employee_id, inputs_hash, gross, deductions, net, employer_cost, fixed, variable,
                               days_employed, days_unpaid, from_date, to_date, document)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
        id,
        run,
        employee,
        hash,
        slip.gross,
        slip.deductions,
        slip.net,
        slip.employer_cost,
        slip.fixed,
        slip.variable,
        slip.days.employed as i32,
        slip.days.unpaid as i32,
        slip.from,
        slip.to,
        document
    )
    .execute(&mut *db)
    .await?;
    let n = slip.lines.len();
    let (mut seq, mut code, mut section, mut label, mut amount, mut carried, mut source) = (
        Vec::with_capacity(n),
        Vec::with_capacity(n),
        Vec::with_capacity(n),
        Vec::with_capacity(n),
        Vec::with_capacity(n),
        Vec::with_capacity(n),
        Vec::with_capacity(n),
    );
    for (i, l) in slip.lines.iter().enumerate() {
        seq.push(i as i32);
        code.push(l.code.clone());
        section.push(match l.section {
            Section::Earning => "earning".to_owned(),
            Section::Deduction => "deduction".to_owned(),
            Section::Employer => "employer".to_owned(),
        });
        label.push(l.label.en.clone());
        amount.push(l.amount);
        carried.push(l.carried);
        source.push(l.source_id.clone().unwrap_or_default());
    }
    sqlx::query!(
        "INSERT INTO payslip_lines (payslip_id, seq, code, section, label, amount, carried, source_id)
         SELECT $1, s, c, sec, lab, a, car, NULLIF(src, '')
           FROM UNNEST($2::int[], $3::text[], $4::text[], $5::text[], $6::numeric[], $7::numeric[], $8::text[]) AS u(s, c, sec, lab, a, car, src)",
        id,
        &seq,
        &code,
        &section,
        &label,
        &amount,
        &carried,
        &source
    )
    .execute(&mut *db)
    .await?;
    Ok(id)
}

/// A warning acknowledged with a reason, by HR. Errors cannot be acknowledged: they have to be fixed.
pub async fn acknowledge(db: &PgPool, caller: &Caller, run: Uuid, issue: Uuid, reason: &str) -> Result<()> {
    acknowledge_many(db, caller, run, &[issue], reason).await.map(|_| ())
}

/// Several warnings with one reason. All or nothing: one error among them refuses the lot.
pub async fn acknowledge_many(db: &PgPool, caller: &Caller, run: Uuid, issues: &[Uuid], reason: &str) -> Result<usize> {
    caller.need(&[Role::Hr])?;
    let reason = reason.trim();
    if reason.chars().count() < 3 || reason.chars().count() > 300 {
        return Err(AppError::invalid("reason", "Say in a few words (3 to 300 characters) why this is right."));
    }
    let mut ids: Vec<Uuid> = issues.to_vec();
    ids.sort();
    ids.dedup();
    if ids.is_empty() || ids.len() > 2_000 {
        return Err(AppError::invalid("issues", "Choose between 1 and 2,000 warnings."));
    }
    let mut tx = db.begin().await?;
    let r = lock_run(&mut tx, run).await?;
    if !matches!(r.status, Status::Calculated) {
        return Err(wrong_step(r.status, "warnings are acknowledged before the run goes to review"));
    }
    made_by(&mut tx, r.period, caller.id).await?;
    let rows = sqlx::query!("SELECT id, severity, code, employee_id FROM run_issues WHERE run_id = $1 AND id = ANY($2)", run, &ids)
        .fetch_all(&mut *tx)
        .await?;
    if rows.len() != ids.len() {
        return Err(AppError::not_found());
    }
    if rows.iter().any(|r| r.severity == "error") {
        return Err(AppError::conflict("blocking", "An error blocks the run until it is fixed. It cannot be acknowledged."));
    }
    sqlx::query!(
        "UPDATE run_issues SET acknowledged_by = $3, acknowledged_at = now(), ack_reason = $4 WHERE run_id = $1 AND id = ANY($2)",
        run,
        &ids,
        caller.id,
        reason
    )
    .execute(&mut *tx)
    .await?;
    for row in &rows {
        audit::record(
            &mut *tx,
            caller,
            "issue.acknowledge",
            "run",
            &run.to_string(),
            row.employee_id,
            json!({ "code": row.code, "reason": reason }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(rows.len())
}

async fn open_issues(db: &mut PgConnection, run: Uuid) -> Result<(i64, i64)> {
    let r = sqlx::query!(
        r#"SELECT count(*) FILTER (WHERE severity = 'error') AS "errors!",
                  count(*) FILTER (WHERE severity = 'warning' AND acknowledged_by IS NULL) AS "unacknowledged!"
             FROM run_issues WHERE run_id = $1"#,
        run
    )
    .fetch_one(&mut *db)
    .await?;
    Ok((r.errors, r.unacknowledged))
}

/// HR sends the run to the approver.
pub async fn submit(db: &PgPool, caller: &Caller, run: Uuid) -> Result<()> {
    caller.need(&[Role::Hr])?;
    let mut tx = db.begin().await?;
    let r = lock_run(&mut tx, run).await?;
    if r.status != Status::Calculated {
        return Err(wrong_step(r.status, "only a calculated run goes to review"));
    }
    if r.stale {
        return Err(AppError::conflict("stale", "Something changed since the last calculation. Calculate again first."));
    }
    made_by(&mut tx, r.period, caller.id).await?;
    let (errors, unacknowledged) = open_issues(&mut tx, run).await?;
    if errors > 0 {
        return Err(AppError::conflict("blocking", format!("{errors} blocking errors have to be fixed first.")));
    }
    if unacknowledged > 0 {
        return Err(AppError::conflict("unacknowledged", format!("Warnings that still need a reason: {unacknowledged}.")));
    }
    sqlx::query!(
        "UPDATE payroll_runs SET status = 'in_review', submitted_by = $2, submitted_at = now(), returned_note = '', version = version + 1 WHERE id = $1",
        run,
        caller.id
    )
    .execute(&mut *tx)
    .await?;
    audit::record(&mut *tx, caller, "run.submit", "run", &run.to_string(), None, json!({ "period": Period::of(r.period) })).await?;
    tx.commit().await?;
    Ok(())
}

/// The finance approver approves. Never the person who calculated or submitted the run.
pub async fn approve(db: &PgPool, caller: &Caller, run: Uuid) -> Result<()> {
    caller.need(&[Role::Finance])?;
    let mut tx = db.begin().await?;
    let r = lock_run(&mut tx, run).await?;
    if r.status != Status::InReview {
        return Err(wrong_step(r.status, "only a run in review can be approved"));
    }
    if r.calculated_by == Some(caller.id) || r.submitted_by == Some(caller.id) || is_maker(&mut tx, r.period, caller.id).await? {
        return Err(AppError::new(
            axum::http::StatusCode::FORBIDDEN,
            "maker_checker",
            "You prepared this run or changed what it depends on, so you cannot approve it. Another finance approver has to.",
        ));
    }
    if r.stale {
        return Err(AppError::conflict("stale", "Something changed since the run was calculated. Send it back to HR."));
    }
    sqlx::query!(
        "UPDATE payroll_runs SET status = 'approved', approved_by = $2, approved_at = now(), version = version + 1 WHERE id = $1",
        run,
        caller.id
    )
    .execute(&mut *tx)
    .await?;
    audit::record(&mut *tx, caller, "run.approve", "run", &run.to_string(), None, json!({ "period": Period::of(r.period) })).await?;
    tx.commit().await?;
    Ok(())
}

/// The approver sends the run back to HR with a note.
pub async fn send_back(db: &PgPool, caller: &Caller, run: Uuid, note: &str) -> Result<()> {
    caller.need(&[Role::Finance])?;
    let note = checked_note(note, 3)?;
    let mut tx = db.begin().await?;
    let r = lock_run(&mut tx, run).await?;
    if r.status != Status::InReview {
        return Err(wrong_step(r.status, "only a run in review can be sent back"));
    }
    sqlx::query!(
        "UPDATE payroll_runs SET status = 'calculated', returned_note = $2, submitted_by = NULL, submitted_at = NULL, version = version + 1 WHERE id = $1",
        run,
        note
    )
    .execute(&mut *tx)
    .await?;
    audit::record(&mut *tx, caller, "run.return", "run", &run.to_string(), None, json!({ "note": note })).await?;
    tx.commit().await?;
    Ok(())
}

/// Paid, once the bank confirmed every salary file of the run.
pub async fn mark_paid(db: &PgPool, caller: &Caller, run: Uuid) -> Result<NaiveDate> {
    caller.need(&[Role::Finance])?;
    let mut tx = db.begin().await?;
    let r = lock_run(&mut tx, run).await?;
    if r.status != Status::Approved {
        return Err(wrong_step(r.status, "only an approved run can be paid"));
    }
    let files = sqlx::query!(
        r#"SELECT count(*) AS "files!", count(*) FILTER (WHERE confirmation IS NULL) AS "unconfirmed!",
                  count(*) FILTER (WHERE NOT valid) AS "invalid!", max(value_date) AS paid_on
             FROM wps_files WHERE run_id = $1 AND current AND purpose = 'salary'"#,
        run
    )
    .fetch_one(&mut *tx)
    .await?;
    // A run that comes to nothing for everybody has no file to wait for.
    let salaries =
        sqlx::query_scalar!(r#"SELECT count(*) AS "n!" FROM payslips WHERE run_id = $1 AND net > 0"#, run).fetch_one(&mut *tx).await?;
    if files.files == 0 && salaries > 0 {
        return Err(AppError::conflict("no_wps", "Create the WPS salary files first."));
    }
    if files.invalid > 0 {
        return Err(AppError::conflict("wps_invalid", "A salary file did not pass validation."));
    }
    if files.unconfirmed > 0 {
        return Err(AppError::conflict("unconfirmed", "Import the bank's confirmation of every salary file first."));
    }
    let paid_on = files.paid_on.unwrap_or_else(crate::clock::uae_today);
    sqlx::query!(
        "UPDATE payroll_runs SET status = 'paid', paid_by = $2, paid_at = now(), paid_on = $3, version = version + 1 WHERE id = $1",
        run,
        caller.id,
        paid_on
    )
    .execute(&mut *tx)
    .await?;
    audit::record(&mut *tx, caller, "run.paid", "run", &run.to_string(), None, json!({ "paid_on": paid_on })).await?;
    tx.commit().await?;
    Ok(paid_on)
}

/// Locked: from now on nothing of this run changes, not even by SQL. Corrections go into a later run.
/// Salaries that the bank rejected are paid again first (`wps::repay`); a run with salaries that never went through
/// is locked only with a note that says how they were paid.
pub async fn lock(db: &PgPool, caller: &Caller, run: Uuid, unpaid_note: Option<&str>) -> Result<()> {
    lock_at(db, caller, run, Utc::now(), unpaid_note).await
}

/// Employees of the run whose salary the bank rejected and nobody paid again.
pub async fn unpaid(db: &mut PgConnection, run: Uuid) -> Result<i64> {
    Ok(sqlx::query_scalar!(
        r#"SELECT count(DISTINCT p.employee_id) AS "n!" FROM wps_payments p JOIN wps_files f ON f.id = p.wps_file_id
            WHERE f.run_id = $1 AND f.current AND NOT p.paid
              AND NOT EXISTS (SELECT 1 FROM wps_payments q JOIN wps_files g ON g.id = q.wps_file_id
                               WHERE g.run_id = $1 AND g.current AND q.employee_id = p.employee_id AND q.paid)"#,
        run
    )
    .fetch_one(&mut *db)
    .await?)
}

/// [`lock`], recording the given time. The demo history uses it to give old runs the time they were locked.
pub async fn lock_at(db: &PgPool, caller: &Caller, run: Uuid, at: chrono::DateTime<Utc>, unpaid_note: Option<&str>) -> Result<()> {
    caller.need(&[Role::Finance])?;
    let note = unpaid_note.map(str::trim).filter(|n| !n.is_empty());
    if note.is_some_and(|n| n.chars().count() > 300) {
        return Err(AppError::invalid("unpaid_note", "At most 300 characters."));
    }
    let mut tx = db.begin().await?;
    let r = lock_run(&mut tx, run).await?;
    if r.status != Status::Paid {
        return Err(wrong_step(r.status, "only a paid run can be locked"));
    }
    let unpaid = unpaid(&mut tx, run).await?;
    if unpaid > 0 && note.is_none_or(|n| n.chars().count() < 10) {
        return Err(AppError::conflict(
            "unpaid_salaries",
            format!(
                "Salaries that the bank rejected and nobody paid again: {unpaid}. Pay them with a repayment file, or say in the note (10 characters or more) how they were paid."
            ),
        ));
    }
    // Corrections that this run paid are settled. Two stay open for the next run: one whose month was changed again
    // after this run was calculated, and one with an overpayment that the cap on deductions left over.
    let settled = sqlx::query!(
        "UPDATE corrections c SET settled_run_id = $1
          WHERE c.settled_run_id IS NULL AND c.closed_at IS NULL AND c.period < $2
            AND c.changed_at <= (SELECT calculated_at FROM payroll_runs WHERE id = $1)
            AND EXISTS (SELECT 1 FROM payslips p WHERE p.run_id = $1 AND p.employee_id = c.employee_id)
            AND NOT EXISTS (SELECT 1 FROM payslip_lines l JOIN payslips p ON p.id = l.payslip_id
                             WHERE p.run_id = $1 AND p.employee_id = c.employee_id AND l.carried > 0
                               AND l.source_id LIKE to_char(c.period, 'YYYY-MM') || ':%')",
        run,
        r.period
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    sqlx::query!(
        "UPDATE payroll_runs SET status = 'locked', locked_by = $2, locked_at = $3, unpaid_note = $4, version = version + 1 WHERE id = $1",
        run,
        caller.id,
        at,
        if unpaid > 0 { note.unwrap_or_default() } else { "" }
    )
    .execute(&mut *tx)
    .await?;
    audit::record(
        &mut *tx,
        caller,
        "run.lock",
        "run",
        &run.to_string(),
        None,
        json!({ "period": Period::of(r.period), "corrections_settled": settled, "unpaid": unpaid, "unpaid_note": note }),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// What a change to the inputs of a day means for payroll.
pub enum Effect {
    /// No run yet, or one that is still open: it becomes stale.
    Open,
    /// The run of that month is locked: the change becomes a correction for the next run.
    Correction,
}

/// The runs of the month of `from` and of every later month, locked in the order of their months. Every writer that
/// depends on a run's state takes its runs this way, first, so that two writers never wait for each other in a circle:
/// the lock order of the program is employee row (where one is needed), then runs by month, then everything else, and
/// the audit log last (its chain lock is taken by the final insert of a transaction).
pub async fn lock_from(db: &mut PgConnection, from: NaiveDate) -> Result<Vec<(Uuid, NaiveDate, Status)>> {
    Ok(sqlx::query!(
        "SELECT id, period, status FROM payroll_runs WHERE period >= date_trunc('month', $1::date)::date ORDER BY period FOR UPDATE",
        from
    )
    .fetch_all(&mut *db)
    .await?
    .into_iter()
    .map(|r| (r.id, r.period, Status::parse(&r.status)))
    .collect())
}

/// Remembers that `user` had a hand in the payroll of `period`. Nobody approves a month they prepared or changed.
pub async fn made_by(db: &mut PgConnection, period: NaiveDate, user: Uuid) -> Result<()> {
    sqlx::query!("INSERT INTO run_makers (period, user_id) VALUES ($1, $2) ON CONFLICT DO NOTHING", period, user).execute(&mut *db).await?;
    Ok(())
}

pub async fn is_maker(db: &mut PgConnection, period: NaiveDate, user: Uuid) -> Result<bool> {
    Ok(sqlx::query_scalar!(r#"SELECT EXISTS (SELECT 1 FROM run_makers WHERE period = $1 AND user_id = $2) AS "e!""#, period, user)
        .fetch_one(&mut *db)
        .await?)
}

/// To be called by everything that changes what payslips depend on, for the months from `from` to `to`.
/// Refuses changes to a month whose run is approved or paid; records corrections for locked months; marks the
/// person who made the change as a maker of every month it reaches, so that they cannot approve it.
/// For somebody who left, a change of an earlier month reaches the month of the last day too: the final settlement
/// counts the days of service and of leave.
pub async fn touch(
    db: &mut PgConnection,
    caller: &Caller,
    employee: Uuid,
    from: NaiveDate,
    to: NaiveDate,
    reason: &str,
) -> Result<Vec<Effect>> {
    let runs = lock_from(&mut *db, from).await?;
    let last_day = sqlx::query_scalar!("SELECT last_day FROM employees WHERE id = $1", employee).fetch_one(&mut *db).await?;
    let to = last_day.map_or(to, |last| to.max(last));
    let mut effects = Vec::new();
    for (_, period, status) in runs.iter().filter(|(_, period, _)| *period <= to) {
        match status {
            Status::Approved | Status::Paid => {
                return Err(AppError::conflict(
                    "run_approved",
                    format!(
                        "The payroll of {} is approved already. Wait until it is locked; the change then goes into the next run.",
                        Period::of(*period).label().en
                    ),
                ));
            }
            Status::Locked => {
                // One open correction for a person and a month: another change of it is noted there, with its time, so
                // that a run calculated before that change does not settle it.
                sqlx::query!(
                    "INSERT INTO corrections AS c (id, employee_id, period, reason, created_by) VALUES ($1, $2, $3, $4, $5)
                     ON CONFLICT (employee_id, period) WHERE settled_run_id IS NULL AND closed_at IS NULL
                     DO UPDATE SET changed_at = clock_timestamp(),
                         reason = CASE WHEN position(excluded.reason IN c.reason) > 0 THEN c.reason
                                       ELSE left(c.reason || '; ' || excluded.reason, 300) END",
                    Uuid::now_v7(),
                    employee,
                    period,
                    reason,
                    caller.id
                )
                .execute(&mut *db)
                .await?;
                effects.push(Effect::Correction);
            }
            _ => effects.push(Effect::Open),
        }
    }
    let first = first_day(Period::of(from));
    if !runs.iter().any(|(_, period, _)| *period == first) {
        made_by(&mut *db, first, caller.id).await?;
    }
    let open: Vec<NaiveDate> =
        runs.iter().filter(|(_, _, s)| matches!(s, Status::Draft | Status::Calculated | Status::InReview)).map(|(_, p, _)| *p).collect();
    for period in &open {
        made_by(&mut *db, *period, caller.id).await?;
    }
    // A correction with no open run yet is paid by the next run that will be opened.
    if open.is_empty()
        && effects.iter().any(|e| matches!(e, Effect::Correction))
        && let Some((_, last, _)) = runs.last()
    {
        made_by(&mut *db, first_day(Period::of(*last).next()), caller.id).await?;
    }
    // Open runs of later months depend on it too (a correction is paid by them).
    sqlx::query!(
        "UPDATE payroll_runs SET stale = true WHERE status IN ('calculated', 'in_review') AND period >= date_trunc('month', $1::date)::date",
        from
    )
    .execute(&mut *db)
    .await?;
    Ok(effects)
}

/// A new bank account changes no amount: approved and locked months stay as they are, and the salary files made from
/// now on use it. An open run has to check the account again. Whoever changed where money goes approves no open run.
pub async fn touch_bank(db: &mut PgConnection, caller: &Caller) -> Result<()> {
    let open = sqlx::query_scalar!(
        "SELECT period FROM payroll_runs WHERE status IN ('draft', 'calculated', 'in_review') ORDER BY period FOR UPDATE"
    )
    .fetch_all(&mut *db)
    .await?;
    for period in &open {
        made_by(&mut *db, *period, caller.id).await?;
    }
    sqlx::query!("UPDATE payroll_runs SET stale = true WHERE status IN ('calculated', 'in_review')").execute(&mut *db).await?;
    Ok(())
}

/// Like [`touch`], for changes that concern everybody (a public holiday).
pub async fn touch_all(db: &mut PgConnection, caller: &Caller, day: NaiveDate) -> Result<()> {
    let runs = lock_from(&mut *db, day).await?;
    let first = first_day(Period::of(day));
    match runs.iter().find(|(_, period, _)| *period == first).map(|(_, _, s)| *s) {
        Some(Status::Approved | Status::Paid | Status::Locked) => {
            Err(AppError::conflict("run_approved", "The payroll of that month is approved or locked; its holidays stay as they were."))
        }
        _ => {
            made_by(&mut *db, first, caller.id).await?;
            sqlx::query!(
                "UPDATE payroll_runs SET stale = true WHERE status IN ('calculated', 'in_review') AND period = date_trunc('month', $1::date)::date",
                day
            )
            .execute(&mut *db)
            .await?;
            Ok(())
        }
    }
}

/// Finance takes an approved run back to HR, as long as the bank has not confirmed any of its salary files: once money
/// moved, a mistake is corrected in the next run instead. The salary files of the run are withdrawn.
pub async fn reopen(db: &PgPool, caller: &Caller, run: Uuid, note: &str) -> Result<()> {
    caller.need(&[Role::Finance])?;
    let note = checked_note(note, 3)?;
    let mut tx = db.begin().await?;
    let r = lock_run(&mut tx, run).await?;
    if r.status != Status::Approved {
        return Err(wrong_step(r.status, "only an approved run can be reopened"));
    }
    let confirmed =
        sqlx::query_scalar!(r#"SELECT count(*) AS "n!" FROM wps_files WHERE run_id = $1 AND current AND confirmation IS NOT NULL"#, run)
            .fetch_one(&mut *tx)
            .await?;
    if confirmed > 0 {
        return Err(AppError::conflict(
            "bank_confirmed",
            "The bank confirmed a salary file of this run: the money moved. Put the correction into the next run instead.",
        ));
    }
    let withdrawn =
        sqlx::query!("UPDATE wps_files SET current = false WHERE run_id = $1 AND current", run).execute(&mut *tx).await?.rows_affected();
    sqlx::query!(
        "UPDATE payroll_runs SET status = 'calculated', approved_by = NULL, approved_at = NULL, submitted_by = NULL, submitted_at = NULL,
                returned_note = $2, version = version + 1
          WHERE id = $1",
        run,
        note
    )
    .execute(&mut *tx)
    .await?;
    audit::record(&mut *tx, caller, "run.reopen", "run", &run.to_string(), None, json!({ "note": note, "files_withdrawn": withdrawn }))
        .await?;
    tx.commit().await?;
    Ok(())
}

fn checked_note(note: &str, min: usize) -> Result<&str> {
    let note = note.trim();
    let n = note.chars().count();
    if n < min || n > 300 {
        return Err(AppError::invalid("note", format!("Write {min} to 300 characters.")));
    }
    Ok(note)
}

#[derive(Serialize, ToSchema)]
pub struct Correction {
    pub id: Uuid,
    pub employee_id: Uuid,
    pub employee_no: String,
    pub name: Text,
    /// The locked month that the change reaches back to.
    pub period: Period,
    pub reason: String,
    pub created_at: chrono::DateTime<Utc>,
    pub created_by: Option<Text>,
    /// False when no run will settle it: the employee left before the next open month and the change does not pay them
    /// anything. HR closes it with a note. A change that still pays somebody who left is paid by the next run.
    pub payable: bool,
}

/// Corrections of locked months that no run has paid yet.
pub async fn open_corrections(db: &PgPool, caller: &Caller) -> Result<Vec<Correction>> {
    caller.need(&[Role::Hr, Role::Finance, Role::Auditor])?;
    let mut conn = db.acquire().await?;
    let next_open = sqlx::query_scalar!(
        "SELECT coalesce(min(period) FILTER (WHERE status <> 'locked'), (max(period) + interval '1 month')::date) FROM payroll_runs"
    )
    .fetch_one(&mut *conn)
    .await?;
    let rows = sqlx::query!(
        r#"SELECT c.id, c.employee_id, e.employee_no, e.name, e.name_ar, c.period, c.reason, c.created_at, e.last_day,
                  u.name AS "by?", u.name_ar AS "by_ar?"
             FROM corrections c JOIN employees e ON e.id = c.employee_id LEFT JOIN users u ON u.id = c.created_by
            WHERE c.settled_run_id IS NULL AND c.closed_at IS NULL
            ORDER BY c.period, e.employee_no"#
    )
    .fetch_all(&mut *conn)
    .await?;
    let sets = payroll::rule_sets(&mut conn).await?;
    let mut open = Vec::with_capacity(rows.len());
    for r in rows {
        let period = Period::of(r.period);
        let payable = match (r.last_day, next_open) {
            (Some(last), Some(next)) if last < next => {
                payroll::correction_pays(&mut conn, &sets, Period::of(next), period, r.employee_id).await?
            }
            _ => true,
        };
        open.push(Correction {
            id: r.id,
            employee_id: r.employee_id,
            employee_no: r.employee_no,
            name: Text::new(r.name, r.name_ar),
            period,
            reason: r.reason,
            created_at: r.created_at,
            created_by: r.by.zip(r.by_ar).map(|(en, ar)| Text::new(en, ar)),
            payable,
        });
    }
    Ok(open)
}

/// HR closes a correction that no run will pay (the employee left; it was settled outside payroll), with a note.
pub async fn close_correction(db: &PgPool, caller: &Caller, id: Uuid, note: &str) -> Result<()> {
    caller.need(&[Role::Hr])?;
    let note = checked_note(note, 10)?;
    let mut tx = db.begin().await?;
    // The runs first, as everywhere: locking a run settles corrections while it holds the run.
    let month = sqlx::query_scalar!("SELECT period FROM corrections WHERE id = $1", id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(AppError::not_found)?;
    let runs = lock_from(&mut tx, month).await?;
    let c = sqlx::query!("SELECT employee_id, period, settled_run_id, closed_at FROM corrections WHERE id = $1 FOR UPDATE", id)
        .fetch_one(&mut *tx)
        .await?;
    if caller.owns(c.employee_id) {
        return Err(own_record());
    }
    if c.settled_run_id.is_some() || c.closed_at.is_some() {
        return Err(AppError::conflict("closed", "This correction is paid or closed already."));
    }
    sqlx::query!("UPDATE corrections SET closed_by = $2, closed_at = now(), close_note = $3 WHERE id = $1", id, caller.id, note)
        .execute(&mut *tx)
        .await?;
    for (_, period, status) in &runs {
        if matches!(status, Status::Draft | Status::Calculated | Status::InReview) {
            made_by(&mut tx, *period, caller.id).await?;
        }
    }
    sqlx::query!("UPDATE payroll_runs SET stale = true WHERE status IN ('calculated', 'in_review') AND period > $1", c.period)
        .execute(&mut *tx)
        .await?;
    audit::record(
        &mut *tx,
        caller,
        "correction.close",
        "employee",
        &c.employee_id.to_string(),
        Some(c.employee_id),
        json!({ "period": Period::of(c.period), "note": note }),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Nobody changes their own pay: another HR person has to.
pub fn own_record() -> AppError {
    AppError::new(axum::http::StatusCode::FORBIDDEN, "own_record", "This is your own pay. Another HR person has to make this change.")
}
