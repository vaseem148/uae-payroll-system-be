//! Putting wrong entries right: a bank account that the bank refused, a leaver who stays, time, items and advances
//! entered by mistake. What an approved month has paid is never deleted; its difference goes into the next run.

use crate::{
    app::AppState,
    audit,
    auth::{Caller, Role},
    error::{AppError, Problem, Result},
    http::{
        Json, Path,
        people::{NewBank, checked_bank},
    },
    runs,
};
use axum::{extract::State, http::StatusCode};
use chrono::NaiveDate;
use ratib_engine::Period;
use serde_json::json;
use uuid::Uuid;

/// HR only, and nobody changes their own pay.
fn may_change(caller: &Caller, employee: Uuid) -> Result<()> {
    caller.need(&[Role::Hr])?;
    if caller.owns(employee) { Err(runs::own_record()) } else { Ok(()) }
}

/// Changes the bank account. Salary files made from now on use it, also the repayment file of a salary that the bank
/// rejected.
#[utoipa::path(put, path = "/api/employees/{id}/bank", tag = "people", security(("bearer" = [])), params(("id" = Uuid, Path)), request_body = NewBank,
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem), (status = 422, body = Problem)))]
pub async fn change_bank(
    State(state): State<AppState>,
    caller: Caller,
    Path(id): Path<Uuid>,
    Json(b): Json<NewBank>,
) -> Result<StatusCode> {
    may_change(&caller, id)?;
    let bank = checked_bank(&b)?;
    let mut tx = state.db.begin().await?;
    sqlx::query_scalar!("SELECT id FROM employees WHERE id = $1 FOR UPDATE", id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(AppError::not_found)?;
    runs::touch_bank(&mut tx, &caller).await?;
    sqlx::query!(
        "INSERT INTO bank_accounts (employee_id, bank_name, iban, routing_code) VALUES ($1, $2, $3, $4)
         ON CONFLICT (employee_id) DO UPDATE SET bank_name = excluded.bank_name, iban = excluded.iban,
                                                 routing_code = excluded.routing_code, updated_at = now()",
        id,
        bank.bank_name,
        bank.iban,
        bank.routing_code
    )
    .execute(&mut *tx)
    .await?;
    let detail = json!({ "bank": bank.bank_name, "iban": crate::documents::mask_iban(&bank.iban) });
    audit::record(&mut *tx, &caller, "bank.change", "employee", &id.to_string(), Some(id), detail).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The employee stays after all. A settlement that a locked month paid is taken back by the next run.
#[utoipa::path(delete, path = "/api/employees/{id}/exit", tag = "people", security(("bearer" = [])), params(("id" = Uuid, Path)),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem), (status = 409, body = Problem)))]
pub async fn cancel_exit(State(state): State<AppState>, caller: Caller, Path(id): Path<Uuid>) -> Result<StatusCode> {
    may_change(&caller, id)?;
    let mut tx = state.db.begin().await?;
    let last_day = sqlx::query_scalar!("SELECT last_day FROM employees WHERE id = $1 FOR UPDATE", id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(AppError::not_found)?
        .ok_or_else(|| AppError::conflict("not_leaving", "No last day is recorded for this employee."))?;
    runs::touch(&mut tx, &caller, id, last_day, NaiveDate::MAX, "The employee stays").await?;
    sqlx::query!("UPDATE employees SET last_day = NULL, exit_reason = NULL WHERE id = $1", id).execute(&mut *tx).await?;
    audit::record(&mut *tx, &caller, "employee.stay", "employee", &id.to_string(), Some(id), json!({ "last_day_was": last_day })).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Removes a time entry. In a locked month the difference becomes a correction.
#[utoipa::path(delete, path = "/api/employees/{id}/time/{entry}", tag = "people", security(("bearer" = [])),
    params(("id" = Uuid, Path), ("entry" = Uuid, Path)),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem), (status = 409, body = Problem)))]
pub async fn remove_time(State(state): State<AppState>, caller: Caller, Path((id, entry)): Path<(Uuid, Uuid)>) -> Result<StatusCode> {
    may_change(&caller, id)?;
    let mut tx = state.db.begin().await?;
    // The employee row, then the runs, then the entry: the order in which entering time takes them.
    sqlx::query_scalar!("SELECT id FROM employees WHERE id = $1 FOR UPDATE", id).fetch_optional(&mut *tx).await?;
    let t = sqlx::query!("SELECT work_date, kind, hours FROM time_entries WHERE id = $1 AND employee_id = $2", entry, id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(AppError::not_found)?;
    runs::touch(&mut tx, &caller, id, t.work_date, t.work_date, "Time removed").await?;
    sqlx::query!("DELETE FROM time_entries WHERE id = $1", entry).execute(&mut *tx).await?;
    let detail = json!({ "date": t.work_date, "kind": t.kind, "hours": t.hours });
    audit::record(&mut *tx, &caller, "time.remove", "employee", &id.to_string(), Some(id), detail).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The last approved, paid or locked month whose payslip has a line of this item or advance.
async fn last_paid(db: &mut sqlx::PgConnection, source: Uuid) -> Result<Option<NaiveDate>> {
    Ok(sqlx::query_scalar!(
        "SELECT max(r.period) FROM payslip_lines l JOIN payslips p ON p.id = l.payslip_id JOIN payroll_runs r ON r.id = p.run_id
          WHERE l.source_id = $1 AND r.status IN ('approved', 'paid', 'locked')",
        source.to_string()
    )
    .fetch_one(&mut *db)
    .await?)
}

/// Removes an item that no approved month has paid. A recurring item that was paid already ends with the last month
/// that paid it; a one-off item that was paid stays.
#[utoipa::path(delete, path = "/api/employees/{id}/items/{item}", tag = "people", security(("bearer" = [])),
    params(("id" = Uuid, Path), ("item" = Uuid, Path)),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem), (status = 409, body = Problem)))]
pub async fn remove_item(State(state): State<AppState>, caller: Caller, Path((id, item)): Path<(Uuid, Uuid)>) -> Result<StatusCode> {
    may_change(&caller, id)?;
    let mut tx = state.db.begin().await?;
    let i =
        sqlx::query!("SELECT category, label, amount, start_period, recurring FROM pay_items WHERE id = $1 AND employee_id = $2", item, id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(AppError::not_found)?;
    // The runs are locked before it is asked who paid the item, so that none is approved in between.
    runs::lock_from(&mut tx, i.start_period).await?;
    let paid = last_paid(&mut tx, item).await?;
    if paid.is_some() && !i.recurring {
        return Err(AppError::conflict("paid_already", "An approved month has paid this item already. Enter the opposite item instead."));
    }
    let from = paid.map_or(i.start_period, |last| Period::of(last).next().start());
    runs::touch(&mut tx, &caller, id, from, NaiveDate::MAX, "Pay item removed").await?;
    match paid {
        Some(last) => sqlx::query!("UPDATE pay_items SET end_period = $2 WHERE id = $1", item, last).execute(&mut *tx).await?,
        None => sqlx::query!("DELETE FROM pay_items WHERE id = $1", item).execute(&mut *tx).await?,
    };
    let detail = json!({ "category": i.category, "label": i.label, "amount": i.amount, "ends_with": paid.map(Period::of) });
    audit::record(&mut *tx, &caller, "item.remove", "employee", &id.to_string(), Some(id), detail).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Removes an advance of which nothing was recovered yet.
#[utoipa::path(delete, path = "/api/employees/{id}/advances/{advance}", tag = "people", security(("bearer" = [])),
    params(("id" = Uuid, Path), ("advance" = Uuid, Path)),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem), (status = 409, body = Problem)))]
pub async fn remove_advance(State(state): State<AppState>, caller: Caller, Path((id, advance)): Path<(Uuid, Uuid)>) -> Result<StatusCode> {
    may_change(&caller, id)?;
    let mut tx = state.db.begin().await?;
    let a = sqlx::query!("SELECT principal, first_period FROM advances WHERE id = $1 AND employee_id = $2", advance, id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(AppError::not_found)?;
    runs::lock_from(&mut tx, a.first_period).await?;
    if last_paid(&mut tx, advance).await?.is_some() {
        return Err(AppError::conflict("paid_already", "An approved month has recovered part of this advance already."));
    }
    runs::touch(&mut tx, &caller, id, a.first_period, NaiveDate::MAX, "Salary advance removed").await?;
    sqlx::query!("DELETE FROM advances WHERE id = $1", advance).execute(&mut *tx).await?;
    audit::record(&mut *tx, &caller, "advance.remove", "employee", &id.to_string(), Some(id), json!({ "principal": a.principal })).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
