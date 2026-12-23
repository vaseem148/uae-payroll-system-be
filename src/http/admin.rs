//! The dashboard, reports, the audit log and the rule sets.

use crate::{
    app::AppState,
    audit,
    auth::{Caller, Role},
    error::{AppError, Problem, Result},
    http::{
        Json, Query, attachment,
        payroll::{RunSummary, period_param, summaries},
    },
    leave::HolidayView,
    payroll,
    reports::{self, CostRow, Journal, Provisions, Register},
};
use axum::{
    extract::State,
    response::{IntoResponse, Response},
};
use chrono::{DateTime, NaiveDate, Utc};
use ratib_engine::{
    Period, Text,
    rules::{RuleRef, Source},
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct Count {
    pub name: Text,
    pub count: i64,
}

#[derive(Serialize, ToSchema)]
pub struct Trend {
    pub period: Period,
    pub headcount: i32,
    #[schema(value_type = String)]
    pub gross: Decimal,
    #[schema(value_type = String)]
    pub net: Decimal,
    /// What the company pays on top of gross pay: its pension share for UAE nationals and the air ticket accrual. The
    /// cost of the month is `gross + employer_cost`.
    #[schema(value_type = String)]
    pub employer_cost: Decimal,
}

#[derive(Serialize, ToSchema)]
pub struct Person {
    pub id: Uuid,
    pub name: Text,
    pub job_title: Text,
    pub date: NaiveDate,
}

#[derive(Serialize, ToSchema)]
pub struct Alert {
    /// error, warning or info.
    pub severity: String,
    pub text: Text,
    /// Where to go in the app: "/runs/…", "/leave".
    pub link: String,
}

#[derive(Serialize, ToSchema)]
pub struct Dashboard {
    pub company: Text,
    pub today: NaiveDate,
    pub current: Option<RunSummary>,
    pub headcount: i64,
    pub nationals: i64,
    pub nationalities: i64,
    pub by_branch: Vec<Count>,
    pub by_department: Vec<Count>,
    pub joiners: Vec<Person>,
    pub leavers: Vec<Person>,
    pub trend: Vec<Trend>,
    pub alerts: Vec<Alert>,
    pub pending_leave: i64,
    pub on_leave_today: i64,
    pub next_holidays: Vec<HolidayView>,
}

/// "1 warning", "3 warnings". The Arabic texts put the number after a colon, where the noun does not change with it.
fn many(n: i64, one: &str, more: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { more })
}

/// This month's run, cost, headcount and what needs attention. Totals only.
#[utoipa::path(get, path = "/api/dashboard", tag = "reports", security(("bearer" = [])), responses((status = 200, body = Dashboard)))]
pub async fn dashboard(State(state): State<AppState>, caller: Caller) -> Result<Json<Dashboard>> {
    caller.need(&[Role::Hr, Role::Finance, Role::Auditor])?;
    let db = &state.db;
    let day = state.config.today();
    let company = payroll::company_name(db).await?;
    let runs = summaries(db, None).await?;
    let mut trend: Vec<Trend> = runs
        .iter()
        .take(15)
        .map(|r| Trend { period: r.period, headcount: r.headcount, gross: r.gross, net: r.net, employer_cost: r.employer_cost })
        .collect();
    trend.reverse();
    let current = runs.iter().position(|r| r.period == Period::of(day)).unwrap_or(0);
    let current = runs.into_iter().nth(current);
    let month = current.as_ref().map_or(Period::of(day), |r| r.period);
    let counts = sqlx::query!(
        r#"SELECT count(*) AS "all!", count(*) FILTER (WHERE uae_national) AS "nationals!", count(DISTINCT nationality) AS "nationalities!"
             FROM employees WHERE join_date <= $1 AND (last_day IS NULL OR last_day >= $1)"#,
        day
    )
    .fetch_one(db)
    .await?;
    let by_branch = sqlx::query!(
        r#"SELECT b.name, b.name_ar, count(e.id) AS "n!" FROM branches b LEFT JOIN employees e ON e.branch_id = b.id
              AND e.join_date <= $1 AND (e.last_day IS NULL OR e.last_day >= $1) GROUP BY b.id ORDER BY b.code"#,
        day
    )
    .fetch_all(db)
    .await?
    .into_iter()
    .map(|r| Count { name: Text::new(r.name, r.name_ar), count: r.n })
    .collect();
    let by_department = sqlx::query!(
        r#"SELECT d.name, d.name_ar, count(e.id) AS "n!" FROM departments d LEFT JOIN employees e ON e.department_id = d.id
              AND e.join_date <= $1 AND (e.last_day IS NULL OR e.last_day >= $1) GROUP BY d.id ORDER BY count(e.id) DESC, d.name"#,
        day
    )
    .fetch_all(db)
    .await?
    .into_iter()
    .map(|r| Count { name: Text::new(r.name, r.name_ar), count: r.n })
    .collect();
    let joiners = sqlx::query!(
        "SELECT id, name, name_ar, job_title, job_title_ar, join_date FROM employees WHERE join_date BETWEEN $1 AND $2 ORDER BY join_date",
        month.start(),
        month.end()
    )
    .fetch_all(db)
    .await?
    .into_iter()
    .map(|r| Person { id: r.id, name: Text::new(r.name, r.name_ar), job_title: Text::new(r.job_title, r.job_title_ar), date: r.join_date })
    .collect();
    let leavers = sqlx::query!(
        r#"SELECT id, name, name_ar, job_title, job_title_ar, last_day AS "last_day!" FROM employees WHERE last_day BETWEEN $1 AND $2 ORDER BY last_day"#,
        month.start(),
        month.end()
    )
    .fetch_all(db)
    .await?
    .into_iter()
    .map(|r| Person { id: r.id, name: Text::new(r.name, r.name_ar), job_title: Text::new(r.job_title, r.job_title_ar), date: r.last_day })
    .collect();
    let leave = sqlx::query!(
        r#"SELECT count(*) FILTER (WHERE status = 'pending') AS "pending!",
                  count(*) FILTER (WHERE status = 'approved' AND start_date <= $1 AND end_date >= $1) AS "today!"
             FROM leave_requests"#,
        day
    )
    .fetch_one(db)
    .await?;
    let next_holidays = sqlx::query!("SELECT day, name, name_ar, hijri, confirmed FROM holidays WHERE day >= $1 ORDER BY day LIMIT 3", day)
        .fetch_all(db)
        .await?
        .into_iter()
        .map(|h| HolidayView { day: h.day, name: Text::new(h.name, h.name_ar), hijri: h.hijri, confirmed: h.confirmed })
        .collect();

    let mut alerts = Vec::new();
    if let Some(r) = &current {
        let link = format!("/runs/{}", r.id);
        let label = r.period.label();
        if r.errors > 0 {
            alerts.push(Alert {
                severity: "error".into(),
                text: Text::new(
                    format!("{} in the run of {}.", many(r.errors, "blocking error", "blocking errors"), label.en),
                    format!("أخطاء تمنع اعتماد رواتب {}: {}.", label.ar, r.errors),
                ),
                link: link.clone(),
            });
        }
        if r.unacknowledged > 0 {
            alerts.push(Alert {
                severity: "warning".into(),
                text: Text::new(
                    format!("{} to review in {}.", many(r.unacknowledged, "warning", "warnings"), label.en),
                    format!("تنبيهات للمراجعة في {}: {}.", label.ar, r.unacknowledged),
                ),
                link: link.clone(),
            });
        }
        if r.stale {
            alerts.push(Alert {
                severity: "warning".into(),
                text: Text::new("Inputs changed since the last calculation.", "تغيرت المدخلات منذ آخر احتساب."),
                link: link.clone(),
            });
        }
        let due = r.wps_due;
        if !matches!(r.status, crate::runs::Status::Paid | crate::runs::Status::Locked) {
            alerts.push(Alert {
                severity: "info".into(),
                text: Text::new(
                    format!("Salaries of {} are due by {} under the WPS rules.", label.en, ratib_engine::text::date(due).en),
                    format!("رواتب {} مستحقة بحلول {} وفق نظام حماية الأجور.", label.ar, ratib_engine::text::date(due).ar),
                ),
                link,
            });
        }
    }
    if leave.pending > 0 {
        alerts.push(Alert {
            severity: "info".into(),
            text: Text::new(
                format!("{} for a decision.", many(leave.pending, "leave request waits", "leave requests wait")),
                format!("طلبات إجازة بانتظار القرار: {}.", leave.pending),
            ),
            link: "/leave".into(),
        });
    }
    let probation = sqlx::query_scalar!(
        r#"SELECT count(*) AS "n!" FROM employees WHERE probation_end BETWEEN $1 AND $1 + 30 AND last_day IS NULL"#,
        day
    )
    .fetch_one(db)
    .await?;
    if probation > 0 {
        alerts.push(Alert {
            severity: "info".into(),
            text: Text::new(
                format!("{} in the next 30 days.", many(probation, "probation period ends", "probation periods end")),
                format!("فترات تجربة تنتهي خلال 30 يومًا: {probation}."),
            ),
            link: "/employees".into(),
        });
    }
    Ok(Json(Dashboard {
        company,
        today: day,
        current,
        headcount: counts.all,
        nationals: counts.nationals,
        nationalities: counts.nationalities,
        by_branch,
        by_department,
        joiners,
        leavers,
        trend,
        alerts,
        pending_leave: leave.pending,
        on_leave_today: leave.today,
        next_holidays,
    }))
}

#[derive(Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
pub struct PeriodQuery {
    /// YYYY-MM
    pub period: String,
    /// json (default) or csv.
    pub format: Option<String>,
}

fn csv(file: &str, body: String) -> Response {
    attachment("text/csv; charset=utf-8", file, body.into_bytes())
}

/// `format` is json (the default) or csv; anything else is refused rather than quietly answered as JSON.
fn wants_csv(format: Option<&str>) -> Result<bool> {
    match format {
        None | Some("json") => Ok(false),
        Some("csv") => Ok(true),
        Some(_) => Err(AppError::invalid("format", "json or csv.")),
    }
}

/// The payroll register of a month: one row per payslip, with totals. Logged as a salary read.
#[utoipa::path(get, path = "/api/reports/register", tag = "reports", security(("bearer" = [])), params(PeriodQuery),
    responses((status = 200, body = Register), (status = 409, body = Problem)))]
pub async fn register(State(state): State<AppState>, caller: Caller, Query(q): Query<PeriodQuery>) -> Result<Response> {
    caller.need(&[Role::Hr, Role::Finance, Role::Auditor])?;
    let period = period_param(&q.period)?;
    let as_csv = wants_csv(q.format.as_deref())?;
    let r = reports::register(&state.db, period).await?;
    audit::salary_read(&state.db, &caller, "register", &period.to_string(), None, json!({ "rows": r.rows.len(), "format": q.format }))
        .await?;
    if as_csv {
        return Ok(csv(&format!("register-{period}.csv"), reports::register_csv(&r)));
    }
    Ok(Json(r).into_response())
}

/// Totals show nobody's pay, except the total of a department, a branch or a cost centre with one person in it.
async fn log_groups_of_one(state: &AppState, caller: &Caller, report: &str, months: &str, rows: &[CostRow]) -> Result<()> {
    let of_one = rows.iter().filter(|r| r.headcount == 1).count();
    if of_one > 0 {
        audit::salary_read(&state.db, caller, report, months, None, json!({ "groups_of_one": of_one })).await?;
    }
    Ok(())
}

#[derive(Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
pub struct CostQuery {
    pub from: String,
    pub to: String,
    /// department (default) or branch.
    pub by: Option<String>,
}

/// Payroll cost per month and department or branch: gross pay and the company's contributions. Logged as a salary read
/// when a row stands for one person.
#[utoipa::path(get, path = "/api/reports/cost", tag = "reports", security(("bearer" = [])), params(CostQuery), responses((status = 200, body = Vec<CostRow>)))]
pub async fn cost(State(state): State<AppState>, caller: Caller, Query(q): Query<CostQuery>) -> Result<Json<Vec<CostRow>>> {
    caller.need(&[Role::Hr, Role::Finance, Role::Auditor])?;
    let (from, to) = (period_param(&q.from)?, period_param(&q.to)?);
    if to < from {
        return Err(AppError::invalid("to", "The last month comes before the first."));
    }
    if from.months_until(to) > 35 {
        return Err(AppError::invalid("to", "At most 36 months at a time."));
    }
    let by_branch = match q.by.as_deref() {
        None | Some("department") => false,
        Some("branch") => true,
        Some(_) => return Err(AppError::invalid("by", "department or branch.")),
    };
    let rows = reports::cost(&state.db, from, to, by_branch).await?;
    log_groups_of_one(&state, &caller, "cost", &format!("{from}..{to}"), &rows).await?;
    Ok(Json(rows))
}

/// Gratuity and leave owed at the end of a month, and the movement since the month before. Logged.
#[utoipa::path(get, path = "/api/reports/provisions", tag = "reports", security(("bearer" = [])), params(PeriodQuery), responses((status = 200, body = Provisions)))]
pub async fn provisions(State(state): State<AppState>, caller: Caller, Query(q): Query<PeriodQuery>) -> Result<Response> {
    caller.need(&[Role::Hr, Role::Finance, Role::Auditor])?;
    let period = period_param(&q.period)?;
    let as_csv = wants_csv(q.format.as_deref())?;
    let p = reports::provisions(&state.db, period).await?;
    audit::salary_read(&state.db, &caller, "provisions", &period.to_string(), None, json!({ "rows": p.rows.len() })).await?;
    if as_csv {
        let cell = reports::csv_cell;
        let mut out = String::from("employee_no,name,department,years,gratuity,leave_days,leave_value\n");
        for r in &p.rows {
            out.push_str(&format!(
                "{},{},{},{},{},{},{}\n",
                cell(&r.employee_no),
                cell(&r.name.en),
                cell(&r.department.en),
                r.years,
                r.gratuity,
                r.leave_days,
                r.leave_value
            ));
        }
        return Ok(csv(&format!("provisions-{period}.csv"), out));
    }
    Ok(Json(p).into_response())
}

/// The journal of an approved run: debits and credits by account and cost centre. As CSV for the ledger. Logged as a
/// salary read when a department has one person.
#[utoipa::path(get, path = "/api/reports/journal", tag = "reports", security(("bearer" = [])), params(PeriodQuery),
    responses((status = 200, body = Journal), (status = 409, body = Problem)))]
pub async fn journal(State(state): State<AppState>, caller: Caller, Query(q): Query<PeriodQuery>) -> Result<Response> {
    caller.need(&[Role::Finance, Role::Auditor, Role::Hr])?;
    let period = period_param(&q.period)?;
    let as_csv = wants_csv(q.format.as_deref())?;
    let j = reports::journal(&state.db, period).await?;
    let departments = reports::cost(&state.db, period, period, false).await?;
    log_groups_of_one(&state, &caller, "journal", &period.to_string(), &departments).await?;
    if as_csv {
        return Ok(csv(&format!("journal-{period}.csv"), reports::journal_csv(&j)));
    }
    Ok(Json(j).into_response())
}

#[derive(Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
pub struct AuditQuery {
    pub action: Option<String>,
    pub subject: Option<Uuid>,
    /// Rows before this sequence number, for the next page.
    pub before: Option<i64>,
    pub limit: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct AuditRow {
    pub seq: i64,
    pub at: DateTime<Utc>,
    /// Who did it, in both languages: the English name is the one kept in the row (and in its hash), the Arabic one
    /// comes from the account. Ratib itself for what the system did ("Ratib", "راتب").
    pub actor: Text,
    pub role: String,
    pub action: String,
    pub entity: String,
    pub entity_id: String,
    pub subject: Option<Text>,
    pub details: Value,
    /// The first 16 hex digits of the row's hash, chained to the row before.
    pub hash: String,
}

/// Amounts of one person that the log keeps in its details: items and advances.
const PAY_IN_DETAILS: [&str; 3] = ["amount", "principal", "instalment"];

/// The audit log, newest first. HR, finance and auditors. Rows that hold amounts are salaries too: showing them is
/// logged.
#[utoipa::path(get, path = "/api/audit", tag = "audit", security(("bearer" = [])), params(AuditQuery), responses((status = 200, body = Vec<AuditRow>)))]
pub async fn audit_log(State(state): State<AppState>, caller: Caller, Query(q): Query<AuditQuery>) -> Result<Json<Vec<AuditRow>>> {
    caller.need(&[Role::Auditor, Role::Hr, Role::Finance])?;
    let limit = q.limit.unwrap_or(100);
    if !(1..=500).contains(&limit) {
        return Err(AppError::invalid("limit", "From 1 to 500 rows."));
    }
    if q.action.as_deref().is_some_and(|a| a.len() > 60) {
        return Err(AppError::invalid("action", "At most 60 characters."));
    }
    let rows = sqlx::query!(
        r#"SELECT a.seq, a.at, a.actor_id, a.actor_name, a.actor_role, a.action, a.entity, a.entity_id, a.details, a.hash,
                  u.name_ar AS "actor_ar?", e.name AS "subject?", e.name_ar AS "subject_ar?"
             FROM audit_log a LEFT JOIN users u ON u.id = a.actor_id LEFT JOIN employees e ON e.id = a.subject_employee
            WHERE ($1::text IS NULL OR a.action = $1 OR starts_with(a.action, $1 || '.')) AND ($2::uuid IS NULL OR a.subject_employee = $2)
              AND ($3::bigint IS NULL OR a.seq < $3)
            ORDER BY a.seq DESC LIMIT $4"#,
        q.action,
        q.subject,
        q.before,
        limit
    )
    .fetch_all(&state.db)
    .await?;
    let with_pay = rows.iter().filter(|r| PAY_IN_DETAILS.iter().any(|key| r.details.get(key).is_some())).count();
    if with_pay > 0 {
        audit::salary_read(&state.db, &caller, "audit", "", q.subject, json!({ "rows": with_pay })).await?;
    }
    Ok(Json(
        rows.into_iter()
            .map(|r| AuditRow {
                seq: r.seq,
                at: r.at,
                actor: actor(r.actor_id, r.actor_name, r.actor_ar),
                role: r.actor_role,
                action: r.action,
                entity: r.entity,
                entity_id: r.entity_id,
                subject: r.subject.zip(r.subject_ar).map(|(a, b)| Text::new(a, b)),
                details: r.details,
                hash: hex::encode(&r.hash[..8.min(r.hash.len())]),
            })
            .collect(),
    ))
}

/// The actor of an audit row in both languages: the account's Arabic name, "راتب" for Ratib itself (no account), and
/// the English name again when there is no Arabic one.
fn actor(id: Option<Uuid>, name: String, name_ar: Option<String>) -> Text {
    match name_ar.filter(|ar| !ar.trim().is_empty()) {
        Some(ar) => Text::new(name, ar),
        None if id.is_none() && name == "Ratib" => Text::new(name, "راتب"),
        None => Text::new(name.clone(), name),
    }
}

#[derive(Serialize, ToSchema)]
pub struct Verified {
    pub checked: i64,
    /// The first number that does not fit the chain, if any: a row that was changed, the row after one that was taken
    /// out, or the first of the newest rows that are missing.
    pub broken_at: Option<i64>,
    pub intact: bool,
    /// The hash at the end of the chain. An auditor who notes it down can tell later that the log up to here is the
    /// same, even if somebody who owns the database had written the whole chain again.
    pub head: Option<String>,
}

/// Walks the whole chain and recomputes every hash.
#[utoipa::path(get, path = "/api/audit/verify", tag = "audit", security(("bearer" = [])), responses((status = 200, body = Verified)))]
pub async fn verify(State(state): State<AppState>, caller: Caller) -> Result<Json<Verified>> {
    caller.need(&[Role::Auditor, Role::Hr, Role::Finance])?;
    let v = sqlx::query!(r#"SELECT checked AS "checked!", broken_at FROM audit_verify()"#).fetch_one(&state.db).await?;
    let head = sqlx::query_scalar!("SELECT hash FROM audit_head").fetch_optional(&state.db).await?.map(hex::encode);
    audit::record(&state.db, &caller, "audit.verify", "audit", "", None, json!({ "checked": v.checked, "broken_at": v.broken_at })).await?;
    Ok(Json(Verified { checked: v.checked, broken_at: v.broken_at, intact: v.broken_at.is_none(), head }))
}

#[derive(Serialize, ToSchema)]
pub struct SourceRow {
    pub key: String,
    pub source: Source,
}

#[derive(Serialize, ToSchema)]
pub struct RuleSetView {
    pub id: String,
    pub name: Text,
    pub effective_from: NaiveDate,
    pub in_force: bool,
    pub rules: Vec<RuleRef>,
    pub sources: Vec<SourceRow>,
}

/// Every rule set: each statutory value with its label, its source and how well the source is verified.
#[utoipa::path(get, path = "/api/rules", tag = "rules", responses((status = 200, body = Vec<RuleSetView>)))]
pub async fn rules(State(state): State<AppState>) -> Result<Json<Vec<RuleSetView>>> {
    let mut conn = state.db.acquire().await?;
    let sets = payroll::rule_sets(&mut conn).await?;
    let current = payroll::in_force(&sets, Period::of(state.config.today())).ok().map(|s| s.id.clone());
    Ok(Json(
        sets.iter()
            .rev()
            .map(|s| RuleSetView {
                id: s.id.clone(),
                name: s.name.clone(),
                effective_from: s.effective_from,
                in_force: current.as_deref() == Some(s.id.as_str()),
                rules: s.all(),
                sources: s.sources.iter().map(|(k, v)| SourceRow { key: k.clone(), source: v.clone() }).collect(),
            })
            .collect(),
    ))
}
