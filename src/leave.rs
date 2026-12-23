//! Leave: balances, requests from the employee portal, approval by the manager (or HR), the public holidays.
//!
//! Parental and study leave count working days (rest days and public holidays do not use leave); the others count
//! calendar days, as the law counts them. Annual leave does too, unless the rule set says that the company's contracts
//! are more generous (`annual_leave.counts_days_off`, Art. 29(7)).

use crate::{
    audit,
    auth::{Caller, Role},
    error::{AppError, Result},
    payroll, runs,
};
use chrono::{Datelike, NaiveDate};
use ratib_engine::{
    Explain, Period, RuleSet, Text,
    leave::{self as rules_leave, LeaveKind},
    period,
    rules::RuleRef,
};
use rust_decimal::{Decimal, prelude::ToPrimitive};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgConnection, PgPool};
use std::collections::HashSet;
use utoipa::ToSchema;
use uuid::Uuid;

fn counts_working_days(rules: &RuleSet, kind: LeaveKind) -> bool {
    match kind {
        LeaveKind::Annual => !rules.annual_leave.counts_days_off.value,
        LeaveKind::Parental | LeaveKind::Study => true,
        _ => false,
    }
}

/// Days of leave that a request uses.
pub fn count_days(
    rules: &RuleSet,
    kind: LeaveKind,
    from: NaiveDate,
    to: NaiveDate,
    rest_days: &[u32],
    holidays: &HashSet<NaiveDate>,
) -> i32 {
    if !counts_working_days(rules, kind) {
        return period::span(from, to) as i32;
    }
    period::days(from, to).filter(|d| !rest_days.contains(&d.weekday().num_days_from_monday()) && !holidays.contains(d)).count() as i32
}

/// [`count_days`] for an employee, with the rest days of their contract and the public holidays.
pub async fn days_of(
    db: &mut PgConnection,
    rules: &RuleSet,
    employee: Uuid,
    kind: LeaveKind,
    from: NaiveDate,
    to: NaiveDate,
) -> Result<i32> {
    let rest = rest_days(db, employee, from).await?;
    let holidays = holidays_between(db, from, to).await?;
    Ok(count_days(rules, kind, from, to, &rest, &holidays))
}

#[derive(Serialize, ToSchema)]
pub struct Entitlement {
    pub kind: LeaveKind,
    pub name: Text,
    /// Days a year, or per event.
    pub days: u32,
    pub per: Text,
    pub rule: Option<RuleRef>,
}

#[derive(Serialize, ToSchema)]
pub struct Balance {
    pub as_of: NaiveDate,
    /// Annual leave days earned up to `as_of`.
    #[schema(value_type = String)]
    pub annual_accrued: Decimal,
    /// Approved annual leave days, taken or planned.
    #[schema(value_type = String)]
    pub annual_taken: Decimal,
    /// Annual leave days in requests that wait for a decision.
    #[schema(value_type = String)]
    pub annual_pending: Decimal,
    /// Accrued minus taken. Pending requests are not subtracted: a new request may use at most
    /// `annual_balance - annual_pending`.
    #[schema(value_type = String)]
    pub annual_balance: Decimal,
    pub annual_explain: Explain,
    /// Sick days of the current year of service (it starts on the day of joining, and again a year later), and what is
    /// left of that year at each rate of pay. During probation sick leave is not paid, so nothing is left at full or
    /// half pay, and its days are not counted here.
    pub sick_used: u32,
    pub sick_full_pay_left: u32,
    pub sick_half_pay_left: u32,
    pub sick_unpaid_left: u32,
    pub entitlements: Vec<Entitlement>,
}

pub async fn balance(db: &mut PgConnection, employee: Uuid, as_of: NaiveDate) -> Result<Balance> {
    let e = sqlx::query!("SELECT join_date, gender, last_day, probation_end FROM employees WHERE id = $1", employee)
        .fetch_optional(&mut *db)
        .await?
        .ok_or_else(AppError::not_found)?;
    let as_of = e.last_day.map_or(as_of, |l| l.min(as_of)).max(e.join_date);
    let sets = payroll::rule_sets(db).await?;
    let rules = payroll::in_force(&sets, Period::of(as_of))?.clone();
    let served = payroll::service_days(db, &rules, &[employee], as_of).await?.remove(&employee).unwrap_or_default();
    let accrued = rules_leave::annual_accrued(&rules, e.join_date, as_of, served.unpaid);
    let sick_since = rules_leave::sick_days_count_from(&rules, e.join_date, e.probation_end, as_of);
    let t = sqlx::query!(
        r#"SELECT coalesce(sum(days) FILTER (WHERE kind = 'annual' AND status = 'approved'), 0)::int AS "taken!",
                  coalesce(sum(days) FILTER (WHERE kind = 'annual' AND status = 'pending'), 0)::int AS "pending!",
                  coalesce(sum(least(end_date, $2) - greatest(start_date, $3) + 1)
                      FILTER (WHERE kind = 'sick' AND status = 'approved' AND start_date <= $2 AND end_date >= $3 AND $3 <= $2), 0)::int AS "sick!"
             FROM leave_requests WHERE employee_id = $1"#,
        employee,
        as_of,
        sick_since
    )
    .fetch_one(&mut *db)
    .await?;
    let s = &rules.sick_leave;
    let used = t.sick.max(0) as u32;
    let in_probation = sick_since > as_of;
    let (full, half) = if in_probation { (0, 0) } else { (s.full_pay_days.value, s.half_pay_days.value) };
    let none = s.unpaid_days.value;
    let taken = Decimal::from(t.taken);
    let pending = Decimal::from(t.pending);
    Ok(Balance {
        as_of,
        annual_accrued: accrued.days,
        annual_taken: taken,
        annual_pending: pending,
        annual_balance: accrued.days - taken,
        annual_explain: accrued.explain,
        sick_used: used,
        sick_full_pay_left: full.saturating_sub(used),
        sick_half_pay_left: (full + half).saturating_sub(used).min(half),
        sick_unpaid_left: (full + half + none).saturating_sub(used).min(none),
        entitlements: entitlements(&rules, e.gender == "female"),
    })
}

fn entitlements(rules: &RuleSet, female: bool) -> Vec<Entitlement> {
    let year = Text::new("a year", "في السنة");
    let event = Text::new("each time", "في كل مرة");
    let mut all = vec![
        Entitlement {
            kind: LeaveKind::Annual,
            name: LeaveKind::Annual.name(),
            days: rules.annual_leave.days_per_year.value.to_u32().unwrap_or(30),
            per: year.clone(),
            rule: rules.cite("annual_leave.days_per_year"),
        },
        Entitlement {
            kind: LeaveKind::Sick,
            name: LeaveKind::Sick.name(),
            days: rules.sick_leave.full_pay_days.value + rules.sick_leave.half_pay_days.value + rules.sick_leave.unpaid_days.value,
            per: year.clone(),
            rule: rules.cite("sick_leave.full_pay_days"),
        },
        Entitlement {
            kind: LeaveKind::Parental,
            name: LeaveKind::Parental.name(),
            days: rules.other_leave.parental_working_days.value,
            per: Text::new("per child, working days", "لكل مولود، أيام عمل"),
            rule: rules.cite("other_leave.parental_working_days"),
        },
        Entitlement {
            kind: LeaveKind::Bereavement,
            name: LeaveKind::Bereavement.name(),
            days: rules.other_leave.bereavement_spouse_days.value,
            per: event.clone(),
            rule: rules.cite("other_leave.bereavement_spouse_days"),
        },
        Entitlement {
            kind: LeaveKind::Study,
            name: LeaveKind::Study.name(),
            days: rules.other_leave.study_days.value,
            per: Text::new("a year, working days", "في السنة، أيام عمل"),
            rule: rules.cite("other_leave.study_days"),
        },
    ];
    if female {
        all.insert(
            2,
            Entitlement {
                kind: LeaveKind::Maternity,
                name: LeaveKind::Maternity.name(),
                days: rules.maternity.full_pay_days.value + rules.maternity.half_pay_days.value,
                per: event,
                rule: rules.cite("maternity.full_pay_days"),
            },
        );
    }
    all
}

#[derive(Deserialize, ToSchema)]
pub struct NewRequest {
    pub kind: LeaveKind,
    pub start_date: NaiveDate,
    /// At most 180 days after `start_date`.
    pub end_date: NaiveDate,
    #[serde(default)]
    #[schema(max_length = 300)]
    pub reason: String,
}

async fn rest_days(db: &mut PgConnection, employee: Uuid, on: NaiveDate) -> Result<Vec<u32>> {
    let days = sqlx::query_scalar!(
        "SELECT rest_days FROM contracts WHERE employee_id = $1 AND effective_from <= $2 ORDER BY effective_from DESC LIMIT 1",
        employee,
        on
    )
    .fetch_optional(&mut *db)
    .await?
    .unwrap_or_else(|| vec![6]);
    Ok(days.into_iter().map(|d| d.clamp(0, 6) as u32).collect())
}

pub async fn holidays_between(db: &mut PgConnection, from: NaiveDate, to: NaiveDate) -> Result<HashSet<NaiveDate>> {
    Ok(sqlx::query_scalar!("SELECT day FROM holidays WHERE day BETWEEN $1 AND $2", from, to)
        .fetch_all(&mut *db)
        .await?
        .into_iter()
        .collect())
}

/// An employee asks for leave, or HR enters it for them.
pub async fn request(db: &PgPool, caller: &Caller, employee: Uuid, r: &NewRequest) -> Result<Uuid> {
    if !caller.owns(employee) && !caller.is(Role::Hr) {
        return Err(AppError::forbidden());
    }
    if r.end_date < r.start_date {
        return Err(AppError::invalid("end_date", "The last day comes before the first."));
    }
    if (r.end_date - r.start_date).num_days() > 180 {
        return Err(AppError::invalid("end_date", "At most 180 days in one request."));
    }
    if r.reason.trim().chars().count() > 300 {
        return Err(AppError::invalid("reason", "At most 300 characters."));
    }
    let mut tx = db.begin().await?;
    // The employee row is locked first: two requests sent at the same moment are checked one after the other, so
    // neither the overlap nor the balance check can be passed twice.
    let e = sqlx::query!("SELECT join_date, last_day, gender FROM employees WHERE id = $1 FOR UPDATE", employee)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(AppError::not_found)?;
    if r.start_date < e.join_date || e.last_day.is_some_and(|l| r.end_date > l) {
        return Err(AppError::invalid("start_date", "The dates are outside the employment."));
    }
    if r.kind == LeaveKind::Maternity && e.gender != "female" {
        return Err(AppError::invalid("kind", "Maternity leave is for the mother; parental leave is for either parent."));
    }
    let overlap = sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT 1 FROM leave_requests WHERE employee_id = $1 AND status IN ('pending', 'approved')
                            AND start_date <= $3 AND end_date >= $2) AS "e!""#,
        employee,
        r.start_date,
        r.end_date
    )
    .fetch_one(&mut *tx)
    .await?;
    if overlap {
        return Err(AppError::conflict("overlap", "There is a request for some of these days already."));
    }
    let sets = payroll::rule_sets(&mut tx).await?;
    let rules = payroll::in_force(&sets, Period::of(r.start_date))?;
    let days = days_of(&mut tx, rules, employee, r.kind, r.start_date, r.end_date).await?;
    if days == 0 {
        return Err(AppError::invalid("start_date", "These days are rest days or public holidays: no leave is needed."));
    }
    within_entitlement(&mut tx, rules, employee, e.join_date, r, days).await?;
    if r.kind == LeaveKind::Annual {
        let b = balance(&mut tx, employee, r.end_date).await?;
        let free = b.annual_balance - b.annual_pending;
        if Decimal::from(days) > free {
            return Err(AppError::conflict(
                "not_enough_leave",
                format!("This needs {days} days; {} are free by {}.", free.round_dp(2), r.end_date),
            ));
        }
    }
    let id = Uuid::now_v7();
    sqlx::query!(
        "INSERT INTO leave_requests (id, employee_id, kind, start_date, end_date, days, status, reason) VALUES ($1, $2, $3, $4, $5, $6, 'pending', $7)",
        id,
        employee,
        r.kind.code(),
        r.start_date,
        r.end_date,
        days,
        r.reason.trim()
    )
    .execute(&mut *tx)
    .await?;
    audit::record(
        &mut *tx,
        caller,
        "leave.request",
        "leave",
        &id.to_string(),
        Some(employee),
        json!({ "kind": r.kind, "from": r.start_date, "to": r.end_date, "days": days }),
    )
    .await?;
    tx.commit().await?;
    Ok(id)
}

/// The limits of the leave that Art. 32 gives for an occasion: they are paid in full, so more days than the law gives
/// are a leave of another kind. Maternity leave ends with the unpaid days of Art. 30. (Annual leave is checked against
/// the balance, and sick leave has its own bands of pay.)
async fn within_entitlement(
    db: &mut PgConnection,
    rules: &RuleSet,
    employee: Uuid,
    join: NaiveDate,
    r: &NewRequest,
    days: i32,
) -> Result<()> {
    let o = &rules.other_leave;
    let too_long = |limit: u32, what: &str| {
        if days as u32 > limit {
            return Err(AppError::conflict("not_enough_leave", format!("{what} is at most {limit} days; this needs {days}.")));
        }
        Ok(())
    };
    match r.kind {
        LeaveKind::Parental => too_long(o.parental_working_days.value, "Parental leave for one child"),
        LeaveKind::Maternity => {
            let m = &rules.maternity;
            let limit = m.full_pay_days.value + m.half_pay_days.value + m.extra_unpaid_days.value;
            // The other requests of the same birth lie within half a year, before or after this one.
            let used = sqlx::query_scalar!(
                r#"SELECT coalesce(sum(days), 0)::int AS "n!" FROM leave_requests
                    WHERE employee_id = $1 AND kind = 'maternity' AND status IN ('pending', 'approved')
                      AND end_date >= $2::date - 180 AND start_date <= $3::date + 180"#,
                employee,
                r.start_date,
                r.end_date
            )
            .fetch_one(&mut *db)
            .await?
            .max(0) as u32;
            if used + days as u32 > limit {
                return Err(AppError::conflict(
                    "not_enough_leave",
                    format!("Maternity leave is at most {limit} days for one birth; {used} are requested already and this needs {days}."),
                ));
            }
            Ok(())
        }
        LeaveKind::Bereavement => too_long(o.bereavement_spouse_days.value, "Bereavement leave"),
        LeaveKind::Study => {
            let years = o.study_service_years.value;
            if join.checked_add_months(chrono::Months::new(12 * years)).is_some_and(|from| r.start_date < from) {
                return Err(AppError::conflict("not_enough_service", format!("Study leave is given after {years} years of service.")));
            }
            let year = r.start_date.year();
            let used = sqlx::query_scalar!(
                r#"SELECT coalesce(sum(days), 0)::int AS "n!" FROM leave_requests
                    WHERE employee_id = $1 AND kind = 'study' AND status IN ('pending', 'approved') AND extract(year FROM start_date) = $2::int"#,
                employee,
                year
            )
            .fetch_one(&mut *db)
            .await?;
            too_long(o.study_days.value.saturating_sub(used.max(0) as u32), &format!("Study leave that is left in {year}"))
        }
        _ => Ok(()),
    }
}

/// The last day whose pay an approved leave can change. The pay of a sick day depends on the sick days before it in the
/// same year of service, and that of a maternity day on the days before it of the same birth, so a leave that is
/// approved or withdrawn reaches to the end of the later ones.
async fn reaches_to(db: &mut PgConnection, employee: Uuid, kind: LeaveKind, start: NaiveDate, end: NaiveDate) -> Result<NaiveDate> {
    let within = match kind {
        LeaveKind::Sick => 366,
        LeaveKind::Maternity => 180,
        _ => return Ok(end),
    };
    let last = sqlx::query_scalar!(
        "SELECT max(end_date) FROM leave_requests WHERE employee_id = $1 AND kind = $2 AND status = 'approved' AND start_date BETWEEN $3 AND $4",
        employee,
        kind.code(),
        start,
        start + chrono::Days::new(within)
    )
    .fetch_one(&mut *db)
    .await?;
    Ok(last.map_or(end, |l| l.max(end)))
}

/// Whether somebody who joined on `join` (and leaves on `last_day`) is employed on every day from `from` to `to`: a
/// leave can be approved only then. One test for `decide` and for `LeaveRow::can_approve`.
fn employed_throughout(join: NaiveDate, last_day: Option<NaiveDate>, from: NaiveDate, to: NaiveDate) -> bool {
    join <= from && last_day.is_none_or(|l| to <= l)
}

/// The manager of the employee, or HR, approves or rejects. Nobody decides on their own leave.
pub async fn decide(db: &PgPool, caller: &Caller, id: Uuid, approve: bool, note: &str) -> Result<()> {
    let note = note.trim();
    if note.chars().count() > 300 {
        return Err(AppError::invalid("note", "At most 300 characters."));
    }
    let mut tx = db.begin().await?;
    let r = sqlx::query!(
        r#"SELECT l.employee_id, l.kind, l.start_date, l.end_date, l.status, e.manager_id, e.join_date, e.last_day
             FROM leave_requests l JOIN employees e ON e.id = l.employee_id WHERE l.id = $1 FOR UPDATE OF e, l"#,
        id
    )
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(AppError::not_found)?;
    let manages = r.manager_id.is_some() && caller.employee_id == r.manager_id;
    if !manages && !caller.is(Role::Hr) {
        return Err(AppError::forbidden());
    }
    if caller.owns(r.employee_id) {
        return Err(AppError::new(axum::http::StatusCode::FORBIDDEN, "own_request", "Somebody else has to decide on your own leave."));
    }
    if r.status != "pending" {
        return Err(AppError::conflict("decided", "This request is decided already."));
    }
    if approve && !employed_throughout(r.join_date, r.last_day, r.start_date, r.end_date) {
        return Err(AppError::conflict(
            "not_employed",
            "The employee is not employed on all of these days any more. Reject the request instead.",
        ));
    }
    if approve {
        let kind = LeaveKind::parse(&r.kind).ok_or_else(AppError::not_found)?;
        let to = reaches_to(&mut tx, r.employee_id, kind, r.start_date, r.end_date).await?;
        runs::touch(&mut tx, caller, r.employee_id, r.start_date, to, "Leave approved").await?;
    }
    sqlx::query!(
        "UPDATE leave_requests SET status = $2, decided_by = $3, decided_at = now(), decision_note = $4 WHERE id = $1",
        id,
        if approve { "approved" } else { "rejected" },
        caller.id,
        note
    )
    .execute(&mut *tx)
    .await?;
    audit::record(
        &mut *tx,
        caller,
        if approve { "leave.approve" } else { "leave.reject" },
        "leave",
        &id.to_string(),
        Some(r.employee_id),
        json!({ "kind": r.kind, "note": note }),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// The employee withdraws a request that is still pending.
pub async fn cancel(db: &PgPool, caller: &Caller, id: Uuid) -> Result<()> {
    let mut tx = db.begin().await?;
    let r = sqlx::query!("SELECT employee_id, status FROM leave_requests WHERE id = $1 FOR UPDATE", id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(AppError::not_found)?;
    if !caller.owns(r.employee_id) {
        return Err(AppError::not_found());
    }
    if r.status != "pending" {
        return Err(AppError::conflict("decided", "Only a pending request can be withdrawn. Ask HR to change an approved one."));
    }
    sqlx::query!("UPDATE leave_requests SET status = 'cancelled' WHERE id = $1", id).execute(&mut *tx).await?;
    audit::record(&mut *tx, caller, "leave.cancel", "leave", &id.to_string(), Some(r.employee_id), json!({})).await?;
    tx.commit().await?;
    Ok(())
}

/// HR withdraws an approved leave that did not happen (the employee came back early, the trip was cancelled). The
/// payroll follows: an open month becomes stale, a locked month gets a correction, an approved month refuses.
pub async fn withdraw(db: &PgPool, caller: &Caller, id: Uuid, note: &str) -> Result<()> {
    caller.need(&[Role::Hr])?;
    let note = note.trim();
    if !(3..=300).contains(&note.chars().count()) {
        return Err(AppError::invalid("note", "Say in 3 to 300 characters why the leave did not happen."));
    }
    let mut tx = db.begin().await?;
    let r = sqlx::query!(
        "SELECT l.employee_id, l.kind, l.start_date, l.end_date, l.status FROM leave_requests l JOIN employees e ON e.id = l.employee_id
          WHERE l.id = $1 FOR UPDATE OF e, l",
        id
    )
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(AppError::not_found)?;
    if caller.owns(r.employee_id) {
        return Err(AppError::new(axum::http::StatusCode::FORBIDDEN, "own_request", "Somebody else has to change your own leave."));
    }
    if r.status != "approved" {
        return Err(AppError::conflict("not_approved", "Only an approved leave can be withdrawn; a pending one is rejected or cancelled."));
    }
    let kind = LeaveKind::parse(&r.kind).ok_or_else(AppError::not_found)?;
    let to = reaches_to(&mut tx, r.employee_id, kind, r.start_date, r.end_date).await?;
    runs::touch(&mut tx, caller, r.employee_id, r.start_date, to, "Leave withdrawn").await?;
    sqlx::query!("UPDATE leave_requests SET status = 'cancelled', decision_note = $2 WHERE id = $1", id, note).execute(&mut *tx).await?;
    audit::record(
        &mut *tx,
        caller,
        "leave.withdraw",
        "leave",
        &id.to_string(),
        Some(r.employee_id),
        json!({ "kind": r.kind, "note": note }),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Serialize, ToSchema)]
pub struct LeaveRow {
    pub id: Uuid,
    pub employee_id: Uuid,
    pub employee_no: String,
    pub name: Text,
    pub department: Text,
    pub kind: LeaveKind,
    pub start_date: NaiveDate,
    pub end_date: NaiveDate,
    pub days: i32,
    pub status: String,
    pub reason: String,
    pub decision_note: String,
    /// Whether the caller may approve or reject it.
    pub can_decide: bool,
    /// Whether it can still be approved: false when the employee is not employed on every one of its days (the last
    /// day of employment came before its end), so the only decision left is to reject it.
    pub can_approve: bool,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// Requests the caller may see between two days: their own, their team's, or (HR, auditor) everybody's.
pub async fn list(
    db: &PgPool,
    caller: &Caller,
    from: NaiveDate,
    to: NaiveDate,
    status: Option<&str>,
    only: Option<Uuid>,
) -> Result<Vec<LeaveRow>> {
    let everybody = caller.is(Role::Hr) || caller.is(Role::Auditor) || caller.is(Role::Finance);
    let rows = sqlx::query!(
        r#"SELECT l.id, l.employee_id, e.employee_no, e.name, e.name_ar, d.name AS dept, d.name_ar AS dept_ar, l.kind,
                  l.start_date, l.end_date, l.days, l.status, l.reason, l.decision_note, l.created_at, e.manager_id,
                  e.join_date, e.last_day
             FROM leave_requests l JOIN employees e ON e.id = l.employee_id JOIN departments d ON d.id = e.department_id
            WHERE l.start_date <= $2 AND l.end_date >= $1 AND ($3::text IS NULL OR l.status = $3)
              AND ($4::uuid IS NULL OR l.employee_id = $4)
              AND ($5 OR l.employee_id = $6 OR e.manager_id = $6)
            ORDER BY l.start_date, e.employee_no"#,
        from,
        to,
        status,
        only,
        everybody,
        caller.employee_id
    )
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|r| {
            let kind = LeaveKind::parse(&r.kind)?;
            let mine = caller.owns(r.employee_id);
            let manages = r.manager_id.is_some() && r.manager_id == caller.employee_id;
            let can_decide = r.status == "pending" && !mine && (manages || caller.is(Role::Hr));
            let employed = employed_throughout(r.join_date, r.last_day, r.start_date, r.end_date);
            Some(LeaveRow {
                id: r.id,
                employee_id: r.employee_id,
                employee_no: r.employee_no,
                name: Text::new(r.name, r.name_ar),
                department: Text::new(r.dept, r.dept_ar),
                kind,
                start_date: r.start_date,
                end_date: r.end_date,
                days: r.days,
                can_decide,
                can_approve: can_decide && employed,
                status: r.status,
                reason: r.reason,
                decision_note: r.decision_note,
                created_at: r.created_at,
            })
        })
        .collect())
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct HolidayView {
    pub day: NaiveDate,
    pub name: Text,
    /// Set by the Hijri calendar: the date is announced when the moon is sighted, and may move.
    pub hijri: bool,
    pub confirmed: bool,
}

pub async fn holidays(db: &PgPool, year: i32) -> Result<Vec<HolidayView>> {
    let from = NaiveDate::from_ymd_opt(year, 1, 1).ok_or_else(|| AppError::invalid("year", "Not a year."))?;
    let to = NaiveDate::from_ymd_opt(year, 12, 31).ok_or_else(|| AppError::invalid("year", "Not a year."))?;
    Ok(sqlx::query!("SELECT day, name, name_ar, hijri, confirmed FROM holidays WHERE day BETWEEN $1 AND $2 ORDER BY day", from, to)
        .fetch_all(db)
        .await?
        .into_iter()
        .map(|h| HolidayView { day: h.day, name: Text::new(h.name, h.name_ar), hijri: h.hijri, confirmed: h.confirmed })
        .collect())
}

/// HR sets a public holiday: Hijri dates are confirmed, or moved, when they are announced.
pub async fn set_holiday(db: &PgPool, caller: &Caller, h: &HolidayView, replaces: Option<NaiveDate>) -> Result<()> {
    caller.need(&[Role::Hr])?;
    let (en, ar) = (h.name.en.trim().chars().count(), h.name.ar.trim().chars().count());
    if !(3..=80).contains(&en) || !(2..=80).contains(&ar) {
        return Err(AppError::invalid("name", "A name in English and in Arabic, up to 80 characters each."));
    }
    let mut tx = db.begin().await?;
    let old = replaces.filter(|o| *o != h.day);
    // The earlier month first: runs are always locked in the order of their months.
    let mut days: Vec<NaiveDate> = std::iter::once(h.day).chain(old).collect();
    days.sort();
    let leaves = leaves_on(&mut tx, &days).await?;
    for d in &days {
        runs::touch_all(&mut tx, caller, *d).await?;
    }
    if let Some(old) = old {
        sqlx::query!("DELETE FROM holidays WHERE day = $1", old).execute(&mut *tx).await?;
    }
    sqlx::query!(
        "INSERT INTO holidays (day, name, name_ar, hijri, confirmed) VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (day) DO UPDATE SET name = EXCLUDED.name, name_ar = EXCLUDED.name_ar, hijri = EXCLUDED.hijri, confirmed = EXCLUDED.confirmed",
        h.day,
        h.name.en.trim(),
        h.name.ar.trim(),
        h.hijri,
        h.confirmed
    )
    .execute(&mut *tx)
    .await?;
    count_again(&mut tx, &leaves).await?;
    audit::record(
        &mut *tx,
        caller,
        "holiday.set",
        "holiday",
        &h.day.to_string(),
        None,
        json!({ "name": h.name, "replaces": replaces, "confirmed": h.confirmed }),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// The leave that lies on one of these days. Its rows are locked, before any run, as when leave is decided.
async fn leaves_on(db: &mut PgConnection, days: &[NaiveDate]) -> Result<Vec<Uuid>> {
    Ok(sqlx::query_scalar!(
        "SELECT id FROM leave_requests l WHERE status IN ('pending', 'approved')
            AND EXISTS (SELECT 1 FROM unnest($1::date[]) d WHERE d BETWEEN l.start_date AND l.end_date)
          ORDER BY id FOR UPDATE",
        days
    )
    .fetch_all(&mut *db)
    .await?)
}

/// Counts the days of leave again after the holidays changed: for a leave in working days, a holiday uses up none. A
/// leave of which nothing would be left keeps its days; it is rejected or withdrawn by a person.
async fn count_again(db: &mut PgConnection, leaves: &[Uuid]) -> Result<()> {
    let sets = payroll::rule_sets(db).await?;
    let rows = sqlx::query!("SELECT id, employee_id, kind, start_date, end_date, days FROM leave_requests WHERE id = ANY($1)", leaves)
        .fetch_all(&mut *db)
        .await?;
    for l in rows {
        let Some(kind) = LeaveKind::parse(&l.kind) else { continue };
        let rules = payroll::in_force(&sets, Period::of(l.start_date))?;
        let days = days_of(db, rules, l.employee_id, kind, l.start_date, l.end_date).await?;
        if days > 0 && days != l.days {
            sqlx::query!("UPDATE leave_requests SET days = $2 WHERE id = $1", l.id, days).execute(&mut *db).await?;
        }
    }
    Ok(())
}

pub async fn remove_holiday(db: &PgPool, caller: &Caller, day: NaiveDate) -> Result<()> {
    caller.need(&[Role::Hr])?;
    let mut tx = db.begin().await?;
    let leaves = leaves_on(&mut tx, &[day]).await?;
    runs::touch_all(&mut tx, caller, day).await?;
    let gone = sqlx::query!("DELETE FROM holidays WHERE day = $1", day).execute(&mut *tx).await?.rows_affected();
    if gone == 0 {
        return Err(AppError::not_found());
    }
    count_again(&mut tx, &leaves).await?;
    audit::record(&mut *tx, caller, "holiday.remove", "holiday", &day.to_string(), None, json!({})).await?;
    tx.commit().await?;
    Ok(())
}
