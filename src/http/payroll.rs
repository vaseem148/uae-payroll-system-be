//! Payroll runs step by step, their payslips, the WPS salary files, CSV imports.

use crate::{
    app::AppState,
    audit,
    auth::{Caller, Role},
    error::{AppError, Problem, Result},
    http::{Created, Json, Path, Query, attachment},
    imports::{self, ImportKind, ImportView},
    jobs,
    payroll::{self, first_day},
    reports,
    runs::{self, Correction, Outcome, Status},
    wps::{self, Confirmed, MonthCompliance, WpsFile},
};
use axum::{body::Bytes, extract::State, http::StatusCode, response::Response};
use chrono::{DateTime, NaiveDate, Utc};
use ratib_engine::{Period, Text, payslip::Payslip};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct RunSummary {
    pub id: Uuid,
    pub period: Period,
    pub status: Status,
    pub rule_set: Option<String>,
    pub headcount: i32,
    /// Basic salary earned. `basic + allowances + overtime + other` is gross pay.
    #[schema(value_type = String)]
    pub basic: Decimal,
    /// Housing, transport and other fixed allowances.
    #[schema(value_type = String)]
    pub allowances: Decimal,
    /// Extra hours, night hours, work on rest days and public holidays.
    #[schema(value_type = String)]
    pub overtime: Decimal,
    /// Everything else earned: items, corrections, final settlement, less days without pay; can be below zero.
    #[schema(value_type = String)]
    pub other: Decimal,
    #[schema(value_type = String)]
    pub gross: Decimal,
    #[schema(value_type = String)]
    pub deductions: Decimal,
    #[schema(value_type = String)]
    pub net: Decimal,
    /// What the company pays on top of gross pay: its pension share for UAE nationals and the air ticket accrual. The
    /// cost of the month is `gross + employer_cost`.
    #[schema(value_type = String)]
    pub employer_cost: Decimal,
    pub errors: i64,
    pub warnings: i64,
    pub unacknowledged: i64,
    pub stale: bool,
    pub calculations: i32,
    /// The day by which the salaries of the month have to be paid under the WPS rules in force for it.
    pub wps_due: NaiveDate,
    pub paid_on: Option<NaiveDate>,
}

pub async fn summaries(db: &sqlx::PgPool, only: Option<Uuid>) -> Result<Vec<RunSummary>> {
    let rows = sqlx::query!(
        r#"SELECT r.id, r.period, r.status, r.rule_set_id, r.headcount, r.gross, r.deductions, r.net, r.employer_cost, r.stale,
                  r.calculations, r.paid_on,
                  count(i.id) FILTER (WHERE i.severity = 'error') AS "errors!",
                  count(i.id) FILTER (WHERE i.severity = 'warning') AS "warnings!",
                  count(i.id) FILTER (WHERE i.severity = 'warning' AND i.acknowledged_by IS NULL) AS "unacknowledged!"
             FROM payroll_runs r LEFT JOIN run_issues i ON i.run_id = r.id
            WHERE ($1::uuid IS NULL OR r.id = $1)
            GROUP BY r.id ORDER BY r.period DESC"#,
        only
    )
    .fetch_all(db)
    .await?;
    let parts = reports::parts_of_runs(db, &rows.iter().map(|r| r.id).collect::<Vec<_>>()).await?;
    let sets = payroll::rule_sets(&mut *db.acquire().await?).await?;
    rows.into_iter()
        .map(|r| {
            let period = Period::of(r.period);
            let parts = parts.get(&r.id).copied().unwrap_or_default();
            Ok(RunSummary {
                id: r.id,
                period,
                status: Status::parse(&r.status),
                rule_set: r.rule_set_id,
                headcount: r.headcount,
                basic: parts.basic,
                allowances: parts.allowances(),
                overtime: parts.overtime,
                other: parts.other,
                gross: r.gross,
                deductions: r.deductions,
                net: r.net,
                employer_cost: r.employer_cost,
                errors: r.errors,
                warnings: r.warnings,
                unacknowledged: r.unacknowledged,
                stale: r.stale,
                calculations: r.calculations,
                wps_due: wps::due_date(&payroll::in_force(&sets, period)?.wps, period),
                paid_on: r.paid_on,
            })
        })
        .collect()
}

/// Every run, newest first. Totals only: no single salary is shown.
#[utoipa::path(get, path = "/api/runs", tag = "payroll", security(("bearer" = [])), responses((status = 200, body = Vec<RunSummary>)))]
pub async fn list(State(state): State<AppState>, caller: Caller) -> Result<Json<Vec<RunSummary>>> {
    caller.need(&[Role::Hr, Role::Finance, Role::Auditor])?;
    Ok(Json(summaries(&state.db, None).await?))
}

#[derive(Deserialize, ToSchema)]
pub struct NewRun {
    pub period: Period,
}

/// Opens the run of the month after the last paid one.
#[utoipa::path(post, path = "/api/runs", tag = "payroll", security(("bearer" = [])), request_body = NewRun,
    responses((status = 201, body = Created), (status = 409, body = Problem)))]
pub async fn create(State(state): State<AppState>, caller: Caller, Json(body): Json<NewRun>) -> Result<(StatusCode, Json<Created>)> {
    let id = runs::create(&state.db, &caller, body.period, state.config.today()).await?;
    Ok((StatusCode::CREATED, Json(Created { id })))
}

#[derive(Serialize, ToSchema)]
pub struct Step {
    /// created, calculated, submitted, approved, paid, locked
    pub step: String,
    pub at: Option<DateTime<Utc>>,
    pub by: Option<Text>,
}

#[derive(Serialize, ToSchema)]
pub struct Acknowledgement {
    pub by: Text,
    pub at: DateTime<Utc>,
    pub reason: String,
}

#[derive(Serialize, ToSchema)]
pub struct RunIssue {
    pub id: Uuid,
    pub employee_id: Option<Uuid>,
    pub employee_no: Option<String>,
    pub name: Option<Text>,
    /// error or warning. Errors block the run; warnings need a reason.
    pub severity: String,
    pub code: String,
    pub message: Text,
    pub reasons: Vec<Text>,
    pub acknowledged: Option<Acknowledgement>,
}

#[derive(Serialize, ToSchema)]
pub struct Abilities {
    pub calculate: bool,
    pub acknowledge: bool,
    pub submit: bool,
    pub approve: bool,
    pub send_back: bool,
    /// Finance takes an approved run back to HR, before the bank confirmed any file.
    pub reopen: bool,
    pub wps: bool,
    pub confirm: bool,
    pub pay: bool,
    /// Finance makes files again for salaries that the bank rejected.
    pub repay: bool,
    pub lock: bool,
}

#[derive(Serialize, ToSchema)]
pub struct RunDetail {
    pub run: RunSummary,
    pub previous: Option<RunSummary>,
    pub steps: Vec<Step>,
    pub returned_note: String,
    pub issues: Vec<RunIssue>,
    pub files: Vec<WpsFile>,
    /// Salaries the bank rejected that were not paid again.
    pub unpaid: i64,
    /// Why the run was locked with unpaid salaries.
    pub unpaid_note: String,
    /// What the caller may do now. The server checks again on each step.
    pub can: Abilities,
    /// The caller calculated or submitted the run, or changed what it depends on: they cannot approve it.
    pub prepared_by_me: bool,
}

/// Issues whose text holds an amount from which one person's pay can be read.
const PAY_IN_ISSUES: [&str; 3] = ["VARIANCE", "NEGATIVE_NET", "DEDUCTIONS_CAPPED"];

/// One run with its steps, its issues and its salary files. Logged as a salary read when an issue names somebody's pay.
#[utoipa::path(get, path = "/api/runs/{id}", tag = "payroll", security(("bearer" = [])), params(("id" = Uuid, Path)),
    responses((status = 200, body = RunDetail), (status = 404, body = Problem)))]
pub async fn detail(State(state): State<AppState>, caller: Caller, Path(id): Path<Uuid>) -> Result<Json<RunDetail>> {
    caller.need(&[Role::Hr, Role::Finance, Role::Auditor])?;
    let run = summaries(&state.db, Some(id)).await?.pop().ok_or_else(AppError::not_found)?;
    let previous_id = sqlx::query_scalar!("SELECT id FROM payroll_runs WHERE period = $1", first_day(run.period.prev()))
        .fetch_optional(&state.db)
        .await?;
    let previous = match previous_id {
        Some(p) => summaries(&state.db, Some(p)).await?.pop(),
        None => None,
    };
    let r = sqlx::query!(
        r#"SELECT r.created_at, r.calculated_at, r.submitted_at, r.approved_at, r.paid_at, r.locked_at, r.returned_note,
                  r.calculated_by, r.submitted_by, r.unpaid_note,
                  EXISTS (SELECT 1 FROM run_makers m WHERE m.period = r.period AND m.user_id = $2) AS "maker!",
                  uc.name AS "created_by?", uc.name_ar AS "created_by_ar?", ul.name AS "calc_by?", ul.name_ar AS "calc_by_ar?",
                  us.name AS "sub_by?", us.name_ar AS "sub_by_ar?", ua.name AS "app_by?", ua.name_ar AS "app_by_ar?",
                  up.name AS "paid_by?", up.name_ar AS "paid_by_ar?", uk.name AS "lock_by?", uk.name_ar AS "lock_by_ar?"
             FROM payroll_runs r
             LEFT JOIN users uc ON uc.id = r.created_by LEFT JOIN users ul ON ul.id = r.calculated_by
             LEFT JOIN users us ON us.id = r.submitted_by LEFT JOIN users ua ON ua.id = r.approved_by
             LEFT JOIN users up ON up.id = r.paid_by LEFT JOIN users uk ON uk.id = r.locked_by
            WHERE r.id = $1"#,
        id,
        caller.id
    )
    .fetch_one(&state.db)
    .await?;
    let who = |en: Option<String>, ar: Option<String>| en.zip(ar).map(|(e, a)| Text::new(e, a));
    let steps = vec![
        Step { step: "created".into(), at: Some(r.created_at), by: who(r.created_by, r.created_by_ar) },
        Step { step: "calculated".into(), at: r.calculated_at, by: who(r.calc_by, r.calc_by_ar) },
        Step { step: "submitted".into(), at: r.submitted_at, by: who(r.sub_by, r.sub_by_ar) },
        Step { step: "approved".into(), at: r.approved_at, by: who(r.app_by, r.app_by_ar) },
        Step { step: "paid".into(), at: r.paid_at, by: who(r.paid_by, r.paid_by_ar) },
        Step { step: "locked".into(), at: r.locked_at, by: who(r.lock_by, r.lock_by_ar) },
    ];
    let issues: Vec<RunIssue> = sqlx::query!(
        r#"SELECT i.id, i.employee_id, e.employee_no AS "employee_no?", e.name AS "name?", e.name_ar AS "name_ar?", i.severity, i.code,
                  i.message, i.reasons, i.acknowledged_at, i.ack_reason, u.name AS "ack_by?", u.name_ar AS "ack_by_ar?"
             FROM run_issues i LEFT JOIN employees e ON e.id = i.employee_id LEFT JOIN users u ON u.id = i.acknowledged_by
            WHERE i.run_id = $1
            ORDER BY i.severity, i.code, e.employee_no NULLS FIRST"#,
        id
    )
    .fetch_all(&state.db)
    .await?
    .into_iter()
    .map(|i| RunIssue {
        id: i.id,
        employee_id: i.employee_id,
        employee_no: i.employee_no,
        name: i.name.zip(i.name_ar).map(|(e, a)| Text::new(e, a)),
        severity: i.severity,
        code: i.code,
        message: serde_json::from_value(i.message).unwrap_or_default(),
        reasons: serde_json::from_value(i.reasons).unwrap_or_default(),
        acknowledged: match (i.acknowledged_at, i.ack_by, i.ack_by_ar) {
            (Some(at), Some(en), Some(ar)) => Some(Acknowledgement { by: Text::new(en, ar), at, reason: i.ack_reason }),
            _ => None,
        },
    })
    .collect();
    let with_pay = issues.iter().filter(|i| i.employee_id.is_some() && PAY_IN_ISSUES.contains(&i.code.as_str())).count();
    if with_pay > 0 {
        audit::salary_read(&state.db, &caller, "run", &id.to_string(), None, json!({ "issues": with_pay })).await?;
    }
    let files = wps::files(&state.db, id).await?;
    let unpaid = runs::unpaid(&mut *state.db.acquire().await?, id).await?;
    let prepared_by_me = r.calculated_by == Some(caller.id) || r.submitted_by == Some(caller.id) || r.maker;
    let hr = caller.is(Role::Hr);
    let fin = caller.is(Role::Finance);
    let s = run.status;
    let salary_files: Vec<&WpsFile> = files.iter().filter(|f| f.purpose == "salary").collect();
    let any_confirmed = salary_files.iter().any(|f| f.confirmed_at.is_some());
    let can = Abilities {
        calculate: hr && matches!(s, Status::Draft | Status::Calculated),
        acknowledge: hr && s == Status::Calculated,
        submit: hr && s == Status::Calculated && run.errors == 0 && run.unacknowledged == 0 && !run.stale,
        approve: fin && s == Status::InReview && !prepared_by_me && !run.stale,
        send_back: fin && s == Status::InReview,
        reopen: fin && s == Status::Approved && !any_confirmed,
        wps: (hr || fin) && s == Status::Approved && !any_confirmed,
        confirm: fin
            && ((s == Status::Approved && !salary_files.is_empty())
                || (s == Status::Paid && files.iter().any(|f| f.purpose == "repayment" && f.confirmed_at.is_none()))),
        pay: fin && s == Status::Approved && !salary_files.is_empty() && salary_files.iter().all(|f| f.valid && f.confirmed_at.is_some()),
        repay: fin && s == Status::Paid && unpaid > 0,
        lock: fin && s == Status::Paid,
    };
    Ok(Json(RunDetail {
        run,
        previous,
        steps,
        returned_note: r.returned_note,
        issues,
        files,
        unpaid,
        unpaid_note: r.unpaid_note,
        can,
        prepared_by_me,
    }))
}

/// Calculates every payslip. Safe to repeat: unchanged inputs change nothing.
#[utoipa::path(post, path = "/api/runs/{id}/calculate", tag = "payroll", security(("bearer" = [])), params(("id" = Uuid, Path)),
    responses((status = 200, body = Outcome), (status = 409, body = Problem), (status = 423, body = Problem)))]
pub async fn calculate(State(state): State<AppState>, caller: Caller, Path(id): Path<Uuid>) -> Result<Json<Outcome>> {
    Ok(Json(runs::calculate(&state.db, &caller, id).await?))
}

#[derive(Deserialize, ToSchema)]
pub struct Reason {
    #[schema(min_length = 3, max_length = 300)]
    pub reason: String,
}

/// A warning is checked and explained.
#[utoipa::path(post, path = "/api/runs/{id}/issues/{issue}/acknowledge", tag = "payroll", security(("bearer" = [])),
    params(("id" = Uuid, Path), ("issue" = Uuid, Path)), request_body = Reason,
    responses((status = 204), (status = 409, body = Problem), (status = 422, body = Problem)))]
pub async fn acknowledge(
    State(state): State<AppState>,
    caller: Caller,
    Path((id, issue)): Path<(Uuid, Uuid)>,
    Json(body): Json<Reason>,
) -> Result<StatusCode> {
    runs::acknowledge(&state.db, &caller, id, issue, &body.reason).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, ToSchema)]
pub struct Acknowledge {
    #[schema(min_items = 1, max_items = 2000)]
    pub issues: Vec<Uuid>,
    #[schema(min_length = 3, max_length = 300)]
    pub reason: String,
}

#[derive(Serialize, ToSchema)]
pub struct Acknowledged {
    pub acknowledged: usize,
}

/// Several warnings with one reason. All or nothing: an error among them refuses the lot.
#[utoipa::path(post, path = "/api/runs/{id}/acknowledge", tag = "payroll", security(("bearer" = [])),
    params(("id" = Uuid, Path)), request_body = Acknowledge,
    responses((status = 200, body = Acknowledged), (status = 409, body = Problem), (status = 422, body = Problem)))]
pub async fn acknowledge_many(
    State(state): State<AppState>,
    caller: Caller,
    Path(id): Path<Uuid>,
    Json(body): Json<Acknowledge>,
) -> Result<Json<Acknowledged>> {
    let acknowledged = runs::acknowledge_many(&state.db, &caller, id, &body.issues, &body.reason).await?;
    Ok(Json(Acknowledged { acknowledged }))
}

/// HR sends the run to the finance approver.
#[utoipa::path(post, path = "/api/runs/{id}/submit", tag = "payroll", security(("bearer" = [])), params(("id" = Uuid, Path)),
    responses((status = 204), (status = 409, body = Problem)))]
pub async fn submit(State(state): State<AppState>, caller: Caller, Path(id): Path<Uuid>) -> Result<StatusCode> {
    runs::submit(&state.db, &caller, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The finance approver approves; never the person who prepared the run.
#[utoipa::path(post, path = "/api/runs/{id}/approve", tag = "payroll", security(("bearer" = [])), params(("id" = Uuid, Path)),
    responses((status = 204), (status = 403, body = Problem), (status = 409, body = Problem)))]
pub async fn approve(State(state): State<AppState>, caller: Caller, Path(id): Path<Uuid>) -> Result<StatusCode> {
    runs::approve(&state.db, &caller, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, ToSchema)]
pub struct Note {
    /// 3 to 300 characters (closing a correction: 10 to 300).
    #[schema(min_length = 3, max_length = 300)]
    pub note: String,
}

/// The approver sends the run back to HR.
#[utoipa::path(post, path = "/api/runs/{id}/return", tag = "payroll", security(("bearer" = [])), params(("id" = Uuid, Path)), request_body = Note,
    responses((status = 204), (status = 409, body = Problem)))]
pub async fn send_back(State(state): State<AppState>, caller: Caller, Path(id): Path<Uuid>, Json(body): Json<Note>) -> Result<StatusCode> {
    runs::send_back(&state.db, &caller, id, &body.note).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Builds the WPS salary files of an approved run, one per establishment, and checks every field.
#[utoipa::path(post, path = "/api/runs/{id}/wps", tag = "wps", security(("bearer" = [])), params(("id" = Uuid, Path)),
    responses((status = 200, body = Vec<WpsFile>), (status = 409, body = Problem)))]
pub async fn make_wps(State(state): State<AppState>, caller: Caller, Path(id): Path<Uuid>) -> Result<Json<Vec<WpsFile>>> {
    Ok(Json(wps::generate(&state.db, &caller, id, state.config.now_uae()).await?))
}

/// Salary files again, for the salaries of a paid run that the bank rejected. Confirm them like the first files.
#[utoipa::path(post, path = "/api/runs/{id}/wps/repay", tag = "wps", security(("bearer" = [])), params(("id" = Uuid, Path)),
    responses((status = 200, body = Vec<WpsFile>), (status = 409, body = Problem), (status = 423, body = Problem)))]
pub async fn repay(State(state): State<AppState>, caller: Caller, Path(id): Path<Uuid>) -> Result<Json<Vec<WpsFile>>> {
    Ok(Json(wps::repay(&state.db, &caller, id, state.config.now_uae()).await?))
}

/// Finance takes an approved run back to HR, before the bank confirmed any of its files. The files are withdrawn.
#[utoipa::path(post, path = "/api/runs/{id}/reopen", tag = "payroll", security(("bearer" = [])), params(("id" = Uuid, Path)), request_body = Note,
    responses((status = 204), (status = 403, body = Problem), (status = 409, body = Problem), (status = 422, body = Problem)))]
pub async fn reopen(State(state): State<AppState>, caller: Caller, Path(id): Path<Uuid>, Json(body): Json<Note>) -> Result<StatusCode> {
    runs::reopen(&state.db, &caller, id, &body.note).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Corrections of locked months that no run has paid yet. `payable` is false when the employee left: HR closes those.
#[utoipa::path(get, path = "/api/corrections", tag = "payroll", security(("bearer" = [])), responses((status = 200, body = Vec<Correction>)))]
pub async fn corrections(State(state): State<AppState>, caller: Caller) -> Result<Json<Vec<Correction>>> {
    Ok(Json(runs::open_corrections(&state.db, &caller).await?))
}

/// HR closes a correction that no run will pay, with a note (10 to 300 characters).
#[utoipa::path(post, path = "/api/corrections/{id}/close", tag = "payroll", security(("bearer" = [])), params(("id" = Uuid, Path)), request_body = Note,
    responses((status = 204), (status = 403, body = Problem), (status = 409, body = Problem), (status = 422, body = Problem)))]
pub async fn close_correction(
    State(state): State<AppState>,
    caller: Caller,
    Path(id): Path<Uuid>,
    Json(body): Json<Note>,
) -> Result<StatusCode> {
    runs::close_correction(&state.db, &caller, id, &body.note).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, ToSchema)]
pub struct Paid {
    pub paid_on: NaiveDate,
}

/// Marks the run paid, once the bank confirmed every file.
#[utoipa::path(post, path = "/api/runs/{id}/paid", tag = "payroll", security(("bearer" = [])), params(("id" = Uuid, Path)),
    responses((status = 200, body = Paid), (status = 409, body = Problem)))]
pub async fn mark_paid(State(state): State<AppState>, caller: Caller, Path(id): Path<Uuid>) -> Result<Json<Paid>> {
    Ok(Json(Paid { paid_on: runs::mark_paid(&state.db, &caller, id).await? }))
}

#[derive(Deserialize, Default, ToSchema)]
pub struct LockBody {
    /// Only when the bank rejected salaries that were not paid again: how they were paid (10 to 300 characters).
    #[serde(default)]
    #[schema(min_length = 10, max_length = 300)]
    pub unpaid_note: Option<String>,
}

/// Locks the run. Nothing of it changes afterwards; corrections go into a later run. The body is optional (`{}`).
#[utoipa::path(post, path = "/api/runs/{id}/lock", tag = "payroll", security(("bearer" = [])), params(("id" = Uuid, Path)),
    request_body(content = Option<LockBody>, description = "Optional: no body, `{}`, or `{\"unpaid_note\": ...}` when salaries are unpaid."),
    responses((status = 204), (status = 409, body = Problem), (status = 422, body = Problem), (status = 423, body = Problem)))]
pub async fn lock(State(state): State<AppState>, caller: Caller, Path(id): Path<Uuid>, body: Bytes) -> Result<StatusCode> {
    let body: LockBody = if body.iter().all(u8::is_ascii_whitespace) {
        LockBody::default()
    } else {
        serde_json::from_slice(&body).map_err(|e| AppError::invalid("unpaid_note", e.to_string()))?
    };
    runs::lock(&state.db, &caller, id, body.unpaid_note.as_deref()).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, ToSchema)]
pub struct PayslipRow {
    pub id: Uuid,
    pub employee_id: Uuid,
    pub employee_no: String,
    pub name: Text,
    pub department: Text,
    pub branch: Text,
    /// Basic salary earned. `basic + allowances + overtime + other` is gross pay.
    #[schema(value_type = String)]
    pub basic: Decimal,
    /// Housing, transport and other fixed allowances.
    #[schema(value_type = String)]
    pub allowances: Decimal,
    /// Extra hours, night hours, work on rest days and public holidays.
    #[schema(value_type = String)]
    pub overtime: Decimal,
    /// Everything else earned: items, corrections, final settlement, less days without pay; can be below zero.
    #[schema(value_type = String)]
    pub other: Decimal,
    #[schema(value_type = String)]
    pub gross: Decimal,
    #[schema(value_type = String)]
    pub deductions: Decimal,
    #[schema(value_type = String)]
    pub net: Decimal,
    /// Net pay of the month before, for the review of changes.
    #[schema(value_type = Option<String>)]
    pub previous_net: Option<Decimal>,
    pub issues: i64,
}

/// The payslips of a run with last month's net pay next to each. Showing them is logged.
#[utoipa::path(get, path = "/api/runs/{id}/payslips", tag = "payroll", security(("bearer" = [])), params(("id" = Uuid, Path)),
    responses((status = 200, body = Vec<PayslipRow>), (status = 404, body = Problem)))]
pub async fn payslips(State(state): State<AppState>, caller: Caller, Path(id): Path<Uuid>) -> Result<Json<Vec<PayslipRow>>> {
    caller.need(&[Role::Hr, Role::Finance, Role::Auditor])?;
    let known = sqlx::query_scalar!(r#"SELECT EXISTS (SELECT 1 FROM payroll_runs WHERE id = $1) AS "e!""#, id).fetch_one(&state.db).await?;
    if !known {
        return Err(AppError::not_found());
    }
    let rows = sqlx::query!(
        r#"SELECT p.id, p.employee_id, e.employee_no, e.name, e.name_ar, d.name AS dept, d.name_ar AS dept_ar, b.name AS branch,
                  b.name_ar AS branch_ar, p.gross, p.deductions, p.net, prev.net AS "previous_net?",
                  (SELECT count(*) FROM run_issues i WHERE i.run_id = p.run_id AND i.employee_id = p.employee_id) AS "issues!"
             FROM payslips p JOIN payroll_runs r ON r.id = p.run_id JOIN employees e ON e.id = p.employee_id
             JOIN departments d ON d.id = e.department_id JOIN branches b ON b.id = e.branch_id
             LEFT JOIN payroll_runs pr ON pr.period = (r.period - interval '1 month')::date
             LEFT JOIN payslips prev ON prev.run_id = pr.id AND prev.employee_id = p.employee_id
            WHERE p.run_id = $1 ORDER BY e.employee_no"#,
        id
    )
    .fetch_all(&state.db)
    .await?;
    let parts = reports::parts_of_payslips(&state.db, &rows.iter().map(|r| r.id).collect::<Vec<_>>()).await?;
    audit::salary_read(&state.db, &caller, "run", &id.to_string(), None, json!({ "payslips": rows.len() })).await?;
    Ok(Json(
        rows.into_iter()
            .map(|r| (parts.get(&r.id).copied().unwrap_or_default(), r))
            .map(|(parts, r)| PayslipRow {
                id: r.id,
                employee_id: r.employee_id,
                employee_no: r.employee_no,
                name: Text::new(r.name, r.name_ar),
                department: Text::new(r.dept, r.dept_ar),
                branch: Text::new(r.branch, r.branch_ar),
                basic: parts.basic,
                allowances: parts.allowances(),
                overtime: parts.overtime,
                other: parts.other,
                gross: r.gross,
                deductions: r.deductions,
                net: r.net,
                previous_net: r.previous_net,
                issues: r.issues,
            })
            .collect(),
    ))
}

#[derive(Serialize, ToSchema)]
pub struct PayslipEmployee {
    pub id: Uuid,
    pub employee_no: String,
    pub name: Text,
    pub job_title: Text,
    pub department: Text,
    pub branch: Text,
}

#[derive(Serialize, ToSchema)]
pub struct PayslipView {
    pub id: Uuid,
    pub run_id: Uuid,
    pub status: Status,
    pub employee: PayslipEmployee,
    /// The engine's whole result: every line with the tree of how it was worked out.
    pub payslip: Payslip,
}

/// One payslip with its explanations. The owner sees their own; HR, finance and auditors any, and that is logged.
#[utoipa::path(get, path = "/api/payslips/{id}", tag = "payroll", security(("bearer" = [])), params(("id" = Uuid, Path)),
    responses((status = 200, body = PayslipView), (status = 404, body = Problem)))]
pub async fn payslip(State(state): State<AppState>, caller: Caller, Path(id): Path<Uuid>) -> Result<Json<PayslipView>> {
    let p = sqlx::query!(
        r#"SELECT p.run_id, r.status, p.document, e.id AS employee_id, e.employee_no, e.name, e.name_ar, e.job_title, e.job_title_ar,
                  d.name AS dept, d.name_ar AS dept_ar, b.name AS branch, b.name_ar AS branch_ar
             FROM payslips p JOIN payroll_runs r ON r.id = p.run_id JOIN employees e ON e.id = p.employee_id
             JOIN departments d ON d.id = e.department_id JOIN branches b ON b.id = e.branch_id WHERE p.id = $1"#,
        id
    )
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    let status = Status::parse(&p.status);
    let own_and_released = caller.owns(p.employee_id) && matches!(status, Status::Approved | Status::Paid | Status::Locked);
    if !own_and_released && !caller.is_staff() {
        return Err(AppError::not_found());
    }
    audit::salary_read(&state.db, &caller, "payslip", &id.to_string(), Some(p.employee_id), json!({})).await?;
    Ok(Json(PayslipView {
        id,
        run_id: p.run_id,
        status,
        employee: PayslipEmployee {
            id: p.employee_id,
            employee_no: p.employee_no,
            name: Text::new(p.name, p.name_ar),
            job_title: Text::new(p.job_title, p.job_title_ar),
            department: Text::new(p.dept, p.dept_ar),
            branch: Text::new(p.branch, p.branch_ar),
        },
        payslip: serde_json::from_value(p.document).map_err(|e| AppError::Internal(e.into()))?,
    }))
}

#[derive(Serialize, ToSchema)]
pub struct MyPayslip {
    pub id: Uuid,
    pub period: Period,
    pub status: Status,
    /// Basic salary earned. `basic + housing + transport + overtime + other` is gross pay.
    #[schema(value_type = String)]
    pub basic: Decimal,
    #[schema(value_type = String)]
    pub housing: Decimal,
    #[schema(value_type = String)]
    pub transport: Decimal,
    /// Extra hours, night hours, work on rest days and public holidays.
    #[schema(value_type = String)]
    pub overtime: Decimal,
    /// Everything else earned: other allowances, items, corrections, final settlement, less days without pay; can be
    /// below zero.
    #[schema(value_type = String)]
    pub other: Decimal,
    #[schema(value_type = String)]
    pub gross: Decimal,
    #[schema(value_type = String)]
    pub deductions: Decimal,
    #[schema(value_type = String)]
    pub net: Decimal,
    pub paid_on: Option<NaiveDate>,
}

/// The caller's own payslips, once approved.
#[utoipa::path(get, path = "/api/me/payslips", tag = "portal", security(("bearer" = [])), responses((status = 200, body = Vec<MyPayslip>)))]
pub async fn my_payslips(State(state): State<AppState>, caller: Caller) -> Result<Json<Vec<MyPayslip>>> {
    let Some(employee) = caller.employee_id else { return Ok(Json(Vec::new())) };
    let rows = sqlx::query!(
        "SELECT p.id, r.period, r.status, p.gross, p.deductions, p.net, r.paid_on FROM payslips p JOIN payroll_runs r ON r.id = p.run_id
          WHERE p.employee_id = $1 AND r.status IN ('approved', 'paid', 'locked') ORDER BY r.period DESC",
        employee
    )
    .fetch_all(&state.db)
    .await?;
    let parts = reports::parts_of_payslips(&state.db, &rows.iter().map(|r| r.id).collect::<Vec<_>>()).await?;
    Ok(Json(
        rows.into_iter()
            .map(|r| (parts.get(&r.id).copied().unwrap_or_default(), r))
            .map(|(parts, r)| MyPayslip {
                id: r.id,
                period: Period::of(r.period),
                status: Status::parse(&r.status),
                basic: parts.basic,
                housing: parts.housing,
                transport: parts.transport,
                overtime: parts.overtime,
                other: parts.other_allowance + parts.other,
                gross: r.gross,
                deductions: r.deductions,
                net: r.net,
                paid_on: r.paid_on,
            })
            .collect(),
    ))
}

/// The salary file as the bank wants it. Only a file without problems can be downloaded.
#[utoipa::path(get, path = "/api/wps/{id}/download", tag = "wps", security(("bearer" = [])), params(("id" = Uuid, Path)),
    responses((status = 200, content_type = "text/plain", body = String), (status = 409, body = Problem)))]
pub async fn download_wps(State(state): State<AppState>, caller: Caller, Path(id): Path<Uuid>) -> Result<Response> {
    let d = wps::download(&state.db, &caller, id).await?;
    Ok(attachment("text/plain; charset=utf-8", &d.file_name, d.content.into_bytes()))
}

#[derive(Deserialize, ToSchema)]
pub struct Simulate {
    pub value_date: NaiveDate,
    /// Person ids (14 digits) whose salary the bank should reject.
    #[serde(default)]
    #[schema(max_items = 1000)]
    pub rejected: Vec<String>,
}

#[derive(Serialize, ToSchema)]
pub struct BankAnswer {
    pub content: String,
}

/// Demo only: what the bank would send back for a file.
#[utoipa::path(post, path = "/api/wps/{id}/simulate", tag = "wps", security(("bearer" = [])), params(("id" = Uuid, Path)), request_body = Simulate,
    responses((status = 200, body = BankAnswer), (status = 404, body = Problem)))]
pub async fn simulate(
    State(state): State<AppState>,
    caller: Caller,
    Path(id): Path<Uuid>,
    Json(body): Json<Simulate>,
) -> Result<Json<BankAnswer>> {
    if !state.config.demo {
        return Err(AppError::not_found());
    }
    if body.rejected.len() > 1_000 {
        return Err(AppError::invalid("rejected", "At most 1,000 person ids."));
    }
    Ok(Json(BankAnswer { content: wps::simulate(&state.db, &caller, id, body.value_date, &body.rejected).await? }))
}

#[derive(Deserialize, ToSchema)]
pub struct Confirmation {
    /// The bank's answer as text, at most 2,000,000 bytes.
    #[schema(max_length = 2000000)]
    pub content: String,
}

/// Imports the bank's confirmation of a salary file.
#[utoipa::path(post, path = "/api/wps/{id}/confirmation", tag = "wps", security(("bearer" = [])), params(("id" = Uuid, Path)), request_body = Confirmation,
    responses((status = 200, body = Confirmed), (status = 409, body = Problem), (status = 422, body = Problem)))]
pub async fn confirm(
    State(state): State<AppState>,
    caller: Caller,
    Path(id): Path<Uuid>,
    Json(body): Json<Confirmation>,
) -> Result<Json<Confirmed>> {
    Ok(Json(wps::confirm(&state.db, &caller, id, &body.content).await?))
}

/// Whether salaries reached people on time, month by month, under the WPS rule in force for each month.
#[utoipa::path(get, path = "/api/reports/wps-compliance", tag = "reports", security(("bearer" = [])), responses((status = 200, body = Vec<MonthCompliance>)))]
pub async fn compliance(State(state): State<AppState>, caller: Caller) -> Result<Json<Vec<MonthCompliance>>> {
    caller.need(&[Role::Hr, Role::Finance, Role::Auditor])?;
    Ok(Json(wps::compliance(&state.db).await?))
}

#[derive(Deserialize, ToSchema)]
pub struct NewImport {
    pub kind: ImportKind,
    #[schema(min_length = 1, max_length = 200)]
    pub file_name: String,
    /// The CSV file as text, at most 2,000,000 bytes and 5,000 rows.
    #[schema(max_length = 2000000)]
    pub content: String,
}

#[derive(Serialize, ToSchema)]
pub struct Queued {
    pub import_id: Uuid,
    pub job_id: Uuid,
}

/// Queues a CSV import. Poll the job, then read the import for its problems.
#[utoipa::path(post, path = "/api/imports", tag = "imports", security(("bearer" = [])), request_body = NewImport,
    responses((status = 202, body = Queued), (status = 422, body = Problem)))]
pub async fn queue_import(
    State(state): State<AppState>,
    caller: Caller,
    Json(body): Json<NewImport>,
) -> Result<(StatusCode, Json<Queued>)> {
    let (import_id, job_id) = imports::queue(&state.db, &caller, body.kind, &body.file_name, &body.content).await?;
    Ok((StatusCode::ACCEPTED, Json(Queued { import_id, job_id })))
}

/// The last 50 imports.
#[utoipa::path(get, path = "/api/imports", tag = "imports", security(("bearer" = [])), responses((status = 200, body = Vec<ImportView>)))]
pub async fn list_imports(State(state): State<AppState>, caller: Caller) -> Result<Json<Vec<ImportView>>> {
    caller.need(&[Role::Hr, Role::Auditor])?;
    Ok(Json(imports::list(&state.db).await?))
}

#[derive(Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
pub struct JobQuery {
    /// Wait up to this many seconds (0 to 10) for the job to finish.
    #[serde(default)]
    #[param(maximum = 10)]
    pub wait: Option<u64>,
}

/// A job: queued, running, done or failed, with its result.
#[utoipa::path(get, path = "/api/jobs/{id}", tag = "jobs", security(("bearer" = [])), params(("id" = Uuid, Path), JobQuery),
    responses((status = 200, body = jobs::JobView), (status = 404, body = Problem)))]
pub async fn job(
    State(state): State<AppState>,
    caller: Caller,
    Path(id): Path<Uuid>,
    Query(q): Query<JobQuery>,
) -> Result<Json<jobs::JobView>> {
    let wait = q.wait.unwrap_or(0);
    if wait > 10 {
        return Err(AppError::invalid("wait", "At most 10 seconds."));
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(wait);
    loop {
        let (view, by) = jobs::get(&state.db, id).await?;
        if by != Some(caller.id) && !caller.is(Role::Hr) {
            return Err(AppError::not_found());
        }
        if matches!(view.status.as_str(), "done" | "failed") || std::time::Instant::now() >= deadline {
            return Ok(Json(view));
        }
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }
}

pub fn period_param(s: &str) -> Result<Period> {
    s.parse().map_err(|_| AppError::invalid("period", "A month as YYYY-MM."))
}
