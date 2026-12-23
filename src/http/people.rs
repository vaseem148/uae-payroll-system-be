//! People and contracts, their inputs (time, items, advances), leave, documents, end of service.

use crate::{
    app::AppState,
    audit,
    auth::{Caller, Role},
    documents::{Kind, Lang, Request, mask_iban},
    error::{AppError, Problem, Result},
    http::{Created, Json, Path, Query, attachment},
    jobs,
    leave::{self, Balance, HolidayView, LeaveRow, NewRequest},
    payroll,
    runs::{self, Status},
    users,
};
use axum::{extract::State, http::StatusCode, response::Response};
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use ratib_engine::{
    Period, Text,
    gratuity::Gratuity,
    ids,
    payslip::{self, Category, Line, TimeKind},
    settlement::Settlement,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
pub struct EmployeeQuery {
    /// Name, number or job title.
    pub q: Option<String>,
    pub branch: Option<Uuid>,
    pub department: Option<Uuid>,
    /// active (default), leaving, left or all.
    pub status: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct EmployeeRow {
    pub id: Uuid,
    pub employee_no: String,
    pub name: Text,
    pub job_title: Text,
    pub department: Text,
    pub branch: Text,
    pub nationality: String,
    pub uae_national: bool,
    pub join_date: NaiveDate,
    pub last_day: Option<NaiveDate>,
    /// The contract in force: `basic + housing + transport + other` is `monthly_gross`.
    #[schema(value_type = String)]
    pub basic: Decimal,
    #[schema(value_type = String)]
    pub housing: Decimal,
    #[schema(value_type = String)]
    pub transport: Decimal,
    #[schema(value_type = String)]
    pub other: Decimal,
    #[schema(value_type = String)]
    pub monthly_gross: Decimal,
}

/// A text for LIKE that stands for itself: somebody who searches for "%" does not mean everybody.
fn literal(s: &str) -> String {
    s.replace('\\', r"\\").replace('%', r"\%").replace('_', r"\_")
}

/// People, with this month's contract gross. Seeing the list is logged as a salary read.
#[utoipa::path(get, path = "/api/employees", tag = "people", security(("bearer" = [])), params(EmployeeQuery),
    responses((status = 200, body = Vec<EmployeeRow>)))]
pub async fn list(State(state): State<AppState>, caller: Caller, Query(q): Query<EmployeeQuery>) -> Result<Json<Vec<EmployeeRow>>> {
    caller.need(&[Role::Hr, Role::Finance, Role::Auditor])?;
    let search = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(|s| format!("%{}%", literal(s)));
    let status = q.status.unwrap_or_else(|| "active".into());
    if !matches!(status.as_str(), "active" | "leaving" | "left" | "all") {
        return Err(AppError::invalid("status", "One of active, leaving, left or all."));
    }
    if q.q.as_deref().is_some_and(|s| s.chars().count() > 100) {
        return Err(AppError::invalid("q", "At most 100 characters."));
    }
    let rows = sqlx::query!(
        r#"SELECT e.id, e.employee_no, e.name, e.name_ar, e.job_title, e.job_title_ar, d.name AS dept, d.name_ar AS dept_ar,
                  b.name AS branch, b.name_ar AS branch_ar, e.nationality, e.uae_national, e.join_date, e.last_day,
                  coalesce(c.basic, 0) AS "basic!", coalesce(c.housing, 0) AS "housing!", coalesce(c.transport, 0) AS "transport!",
                  coalesce(c.other, 0) AS "other!"
             FROM employees e JOIN departments d ON d.id = e.department_id JOIN branches b ON b.id = e.branch_id
             LEFT JOIN LATERAL (SELECT * FROM contracts k WHERE k.employee_id = e.id AND k.effective_from <= greatest($5, e.join_date)
                                 ORDER BY k.effective_from DESC LIMIT 1) c ON true
            WHERE ($1::text IS NULL OR e.name ILIKE $1 OR e.name_ar ILIKE $1 OR e.employee_no ILIKE $1 OR e.job_title ILIKE $1)
              AND ($2::uuid IS NULL OR e.branch_id = $2) AND ($3::uuid IS NULL OR e.department_id = $3)
              AND CASE $4 WHEN 'all' THEN true
                          WHEN 'left' THEN e.last_day < $5
                          WHEN 'leaving' THEN e.last_day >= $5
                          ELSE e.last_day IS NULL OR e.last_day >= $5 END
            ORDER BY e.employee_no"#,
        search,
        q.branch,
        q.department,
        status.as_str(),
        state.config.today()
    )
    .fetch_all(&state.db)
    .await?;
    // Who was looked at: the filters, and the person when the filters led to exactly one.
    let only = if let [one] = rows.as_slice() { Some(one.id) } else { None };
    let filters = json!({ "rows": rows.len(), "status": status, "q": q.q, "branch": q.branch, "department": q.department });
    audit::salary_read(&state.db, &caller, "employees", "", only, filters).await?;
    Ok(Json(
        rows.into_iter()
            .map(|r| EmployeeRow {
                id: r.id,
                employee_no: r.employee_no,
                name: Text::new(r.name, r.name_ar),
                job_title: Text::new(r.job_title, r.job_title_ar),
                department: Text::new(r.dept, r.dept_ar),
                branch: Text::new(r.branch, r.branch_ar),
                nationality: r.nationality,
                uae_national: r.uae_national,
                join_date: r.join_date,
                last_day: r.last_day,
                basic: r.basic,
                housing: r.housing,
                transport: r.transport,
                other: r.other,
                monthly_gross: r.basic + r.housing + r.transport + r.other,
            })
            .collect(),
    ))
}

#[derive(Serialize, ToSchema)]
pub struct ContractView {
    pub id: Uuid,
    pub version: i32,
    pub effective_from: NaiveDate,
    pub effective_to: Option<NaiveDate>,
    #[schema(value_type = String)]
    pub basic: Decimal,
    #[schema(value_type = String)]
    pub housing: Decimal,
    #[schema(value_type = String)]
    pub transport: Decimal,
    #[schema(value_type = String)]
    pub other: Decimal,
    #[schema(value_type = String)]
    pub gross: Decimal,
    /// 0 is Monday, 6 is Sunday.
    pub rest_days: Vec<i16>,
    #[schema(value_type = String)]
    pub air_ticket_annual: Decimal,
    pub note: String,
}

#[derive(Serialize, ToSchema)]
pub struct Bank {
    pub bank_name: String,
    /// In full for HR and the owner, masked for everybody else.
    pub iban: String,
    pub routing_code: String,
}

#[derive(Serialize, ToSchema)]
pub struct PayslipLink {
    pub id: Uuid,
    pub period: Period,
    pub status: Status,
    #[schema(value_type = String)]
    pub net: Decimal,
}

/// A recent input of a person: a time entry, a pay item or a salary advance. The parts come as data, the app writes the
/// sentence in the reader's language.
#[derive(Serialize, ToSchema)]
pub struct InputRow {
    pub id: Uuid,
    /// time, item or advance.
    pub kind: String,
    pub label: Text,
    /// The day worked, the first month of an item, the day an advance was granted.
    pub date: NaiveDate,
    /// The hours of a time entry, the amount of an item, the whole advance.
    #[schema(value_type = String)]
    pub amount: Decimal,
    /// What a person typed with a time entry or an advance; "" when nothing (and for items, whose label says it).
    pub note: String,
    /// Items: bonus, commission, allowance, reimbursement, other_earning, advance, loan, overpayment, fine, damage,
    /// court_debt or other_deduction. Null for time and advances.
    pub category: Option<String>,
    /// Items: paid or taken every month from the first one on. False for time and advances.
    pub recurring: bool,
    /// Items: the last month of an item that ends. Null when it does not end, and for time and advances.
    pub until: Option<Period>,
    /// Advances: what is recovered each month. Null for time and items.
    #[schema(value_type = Option<String>)]
    pub instalment: Option<Decimal>,
    /// Advances: the first month of recovery. Null for time and items.
    pub from: Option<Period>,
}

#[derive(Serialize, ToSchema)]
pub struct EmployeeDetail {
    pub id: Uuid,
    pub employee_no: String,
    pub name: Text,
    pub email: String,
    pub phone: String,
    pub nationality: String,
    pub uae_national: bool,
    pub gender: String,
    pub birth_date: NaiveDate,
    pub job_title: Text,
    pub department: Text,
    pub department_id: Uuid,
    pub branch: Text,
    pub branch_id: Uuid,
    pub manager: Option<Text>,
    pub person_id: String,
    pub labour_card_no: String,
    pub emirates_id: String,
    pub join_date: NaiveDate,
    pub probation_end: Option<NaiveDate>,
    pub last_day: Option<NaiveDate>,
    pub exit_reason: Option<String>,
    pub pension_scheme: Option<String>,
    pub bank: Option<Bank>,
    pub contracts: Vec<ContractView>,
    pub payslips: Vec<PayslipLink>,
    pub inputs: Vec<InputRow>,
}

/// One person: details, contract versions, bank, payslips, recent inputs. Logged when it is not the caller.
#[utoipa::path(get, path = "/api/employees/{id}", tag = "people", security(("bearer" = [])), params(("id" = Uuid, Path)),
    responses((status = 200, body = EmployeeDetail), (status = 404, body = Problem)))]
pub async fn detail(State(state): State<AppState>, caller: Caller, Path(id): Path<Uuid>) -> Result<Json<EmployeeDetail>> {
    if !caller.is_staff() && !caller.owns(id) {
        return Err(AppError::not_found());
    }
    let e = sqlx::query!(
        r#"SELECT e.*, d.name AS dept, d.name_ar AS dept_ar, b.name AS branch, b.name_ar AS branch_ar,
                  m.name AS "manager?", m.name_ar AS "manager_ar?", a.bank_name AS "bank_name?", a.iban AS "iban?", a.routing_code AS "routing?"
             FROM employees e JOIN departments d ON d.id = e.department_id JOIN branches b ON b.id = e.branch_id
             LEFT JOIN employees m ON m.id = e.manager_id LEFT JOIN bank_accounts a ON a.employee_id = e.id WHERE e.id = $1"#,
        id
    )
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    let contracts = sqlx::query!(
        "SELECT id, version, effective_from, effective_to, basic, housing, transport, other, rest_days, air_ticket_annual, note
           FROM contracts WHERE employee_id = $1 ORDER BY version DESC",
        id
    )
    .fetch_all(&state.db)
    .await?
    .into_iter()
    .map(|c| ContractView {
        id: c.id,
        version: c.version,
        effective_from: c.effective_from,
        effective_to: c.effective_to,
        gross: c.basic + c.housing + c.transport + c.other,
        basic: c.basic,
        housing: c.housing,
        transport: c.transport,
        other: c.other,
        rest_days: c.rest_days,
        air_ticket_annual: c.air_ticket_annual,
        note: c.note,
    })
    .collect();
    let released_only = !caller.is_staff();
    let payslips = sqlx::query!(
        "SELECT p.id, r.period, r.status, p.net FROM payslips p JOIN payroll_runs r ON r.id = p.run_id
          WHERE p.employee_id = $1 AND (NOT $2 OR r.status IN ('approved', 'paid', 'locked')) ORDER BY r.period DESC",
        id,
        released_only
    )
    .fetch_all(&state.db)
    .await?
    .into_iter()
    .map(|p| PayslipLink { id: p.id, period: Period::of(p.period), status: Status::parse(&p.status), net: p.net })
    .collect();
    let mut inputs: Vec<InputRow> = Vec::new();
    for t in sqlx::query!(
        "SELECT id, work_date, kind, hours, note FROM time_entries WHERE employee_id = $1 ORDER BY work_date DESC LIMIT 20",
        id
    )
    .fetch_all(&state.db)
    .await?
    {
        let label = match t.kind.as_str() {
            "overtime" => Text::new("Overtime", "عمل إضافي"),
            "night_overtime" => Text::new("Night overtime", "عمل إضافي ليلي"),
            "rest_day" => Text::new("Work on a rest day", "عمل في يوم الراحة"),
            "public_holiday" => Text::new("Work on a public holiday", "عمل في عطلة رسمية"),
            _ => Text::new("Unpaid absence", "غياب بدون أجر"),
        };
        inputs.push(InputRow {
            id: t.id,
            kind: "time".into(),
            label,
            date: t.work_date,
            amount: t.hours,
            note: t.note,
            category: None,
            recurring: false,
            until: None,
            instalment: None,
            from: None,
        });
    }
    for i in sqlx::query!(
        "SELECT id, category, label, label_ar, amount, start_period, end_period, recurring
           FROM pay_items WHERE employee_id = $1 ORDER BY start_period DESC LIMIT 20",
        id
    )
    .fetch_all(&state.db)
    .await?
    {
        inputs.push(InputRow {
            id: i.id,
            kind: "item".into(),
            label: Text::new(i.label, i.label_ar),
            date: i.start_period,
            amount: i.amount,
            note: String::new(),
            category: Some(i.category),
            recurring: i.recurring,
            until: i.end_period.filter(|_| i.recurring).map(Period::of),
            instalment: None,
            from: None,
        });
    }
    for a in sqlx::query!(
        "SELECT id, principal, instalment, first_period, granted_on, note FROM advances WHERE employee_id = $1 ORDER BY granted_on DESC",
        id
    )
    .fetch_all(&state.db)
    .await?
    {
        inputs.push(InputRow {
            id: a.id,
            kind: "advance".into(),
            label: Text::new("Salary advance", "سلفة راتب"),
            date: a.granted_on,
            amount: a.principal,
            note: a.note,
            category: None,
            recurring: false,
            until: None,
            instalment: Some(a.instalment),
            from: Some(Period::of(a.first_period)),
        });
    }
    inputs.sort_by_key(|i| std::cmp::Reverse(i.date));
    let full_iban = caller.is(Role::Hr) || caller.owns(id);
    audit::salary_read(&state.db, &caller, "employee", &id.to_string(), Some(id), json!({})).await?;
    Ok(Json(EmployeeDetail {
        id,
        employee_no: e.employee_no,
        name: Text::new(e.name, e.name_ar),
        email: e.email,
        phone: e.phone,
        nationality: e.nationality,
        uae_national: e.uae_national,
        gender: e.gender,
        birth_date: e.birth_date,
        job_title: Text::new(e.job_title, e.job_title_ar),
        department: Text::new(e.dept, e.dept_ar),
        department_id: e.department_id,
        branch: Text::new(e.branch, e.branch_ar),
        branch_id: e.branch_id,
        manager: e.manager.zip(e.manager_ar).map(|(a, b)| Text::new(a, b)),
        person_id: e.person_id,
        labour_card_no: e.labour_card_no,
        emirates_id: e.emirates_id,
        join_date: e.join_date,
        probation_end: e.probation_end,
        last_day: e.last_day,
        exit_reason: e.exit_reason,
        pension_scheme: e.pension_scheme,
        bank: match (e.bank_name, e.iban, e.routing) {
            (Some(bank_name), Some(iban), Some(routing_code)) => {
                Some(Bank { bank_name, iban: if full_iban { iban } else { mask_iban(&iban) }, routing_code })
            }
            _ => None,
        },
        contracts,
        payslips,
        inputs,
    }))
}

#[derive(Serialize, ToSchema)]
pub struct Choice {
    pub id: Uuid,
    pub code: String,
    pub name: Text,
}

#[derive(Serialize, ToSchema)]
pub struct Organisation {
    pub company: Text,
    pub branches: Vec<Choice>,
    pub departments: Vec<Choice>,
    pub managers: Vec<Choice>,
    pub pension_schemes: Vec<Choice>,
}

/// Branches, departments and managers, for forms and filters.
#[utoipa::path(get, path = "/api/organisation", tag = "people", security(("bearer" = [])), responses((status = 200, body = Organisation)))]
pub async fn organisation(State(state): State<AppState>, caller: Caller) -> Result<Json<Organisation>> {
    caller.need(&[Role::Hr, Role::Finance, Role::Auditor])?;
    let company = payroll::company_name(&state.db).await?;
    let branches = sqlx::query!("SELECT id, code, name, name_ar FROM branches ORDER BY code")
        .fetch_all(&state.db)
        .await?
        .into_iter()
        .map(|b| Choice { id: b.id, code: b.code, name: Text::new(b.name, b.name_ar) })
        .collect();
    let departments = sqlx::query!("SELECT id, code, name, name_ar FROM departments ORDER BY name")
        .fetch_all(&state.db)
        .await?
        .into_iter()
        .map(|d| Choice { id: d.id, code: d.code, name: Text::new(d.name, d.name_ar) })
        .collect();
    let managers = sqlx::query!(
        "SELECT DISTINCT m.id, m.employee_no, m.name, m.name_ar FROM employees m JOIN employees e ON e.manager_id = m.id WHERE m.last_day IS NULL ORDER BY m.name"
    )
    .fetch_all(&state.db)
    .await?
    .into_iter()
    .map(|m| Choice { id: m.id, code: m.employee_no, name: Text::new(m.name, m.name_ar) })
    .collect();
    let mut conn = state.db.acquire().await?;
    let sets = payroll::rule_sets(&mut conn).await?;
    let pension_schemes = sets
        .last()
        .map(|s| s.pension.iter().map(|(k, v)| Choice { id: Uuid::nil(), code: k.clone(), name: v.name.clone() }).collect())
        .unwrap_or_default();
    Ok(Json(Organisation { company, branches, departments, managers, pension_schemes }))
}

#[derive(Deserialize, ToSchema)]
pub struct NewContract {
    pub effective_from: NaiveDate,
    #[serde(deserialize_with = "crate::http::money")]
    #[schema(value_type = String, pattern = r"^[0-9]{1,7}(\.[0-9]{1,2})?$", example = "4500.00")]
    pub basic: Decimal,
    #[serde(default, deserialize_with = "crate::http::money")]
    #[schema(value_type = String, pattern = r"^[0-9]{1,7}(\.[0-9]{1,2})?$", example = "1500.00")]
    pub housing: Decimal,
    #[serde(default, deserialize_with = "crate::http::money")]
    #[schema(value_type = String, pattern = r"^[0-9]{1,7}(\.[0-9]{1,2})?$", example = "1500.00")]
    pub transport: Decimal,
    #[serde(default, deserialize_with = "crate::http::money")]
    #[schema(value_type = String, pattern = r"^[0-9]{1,7}(\.[0-9]{1,2})?$", example = "1500.00")]
    pub other: Decimal,
    #[serde(default)]
    /// One to three days, 0 (Monday) to 6 (Sunday). Sunday when left out.
    #[schema(min_items = 1, max_items = 3)]
    pub rest_days: Option<Vec<i16>>,
    #[serde(default, deserialize_with = "crate::http::money_opt")]
    #[schema(value_type = Option<String>, pattern = r"^[0-9]{1,7}(\.[0-9]{1,2})?$", example = "3200.00")]
    pub air_ticket_annual: Option<Decimal>,
    #[serde(default)]
    #[schema(max_length = 200)]
    pub note: String,
}

#[derive(Deserialize, ToSchema)]
pub struct NewBank {
    #[schema(min_length = 2, max_length = 80)]
    pub bank_name: String,
    /// A UAE IBAN: AE and 21 digits, spaces allowed, check digits must match.
    #[schema(max_length = 34, example = "AE070331234567890123456")]
    pub iban: String,
    #[schema(pattern = r"^[0-9]{9}$", example = "809510104")]
    pub routing_code: String,
}

#[derive(Deserialize, ToSchema)]
pub struct NewEmployee {
    #[schema(min_length = 2, max_length = 80)]
    pub name: String,
    #[schema(min_length = 2, max_length = 80)]
    pub name_ar: String,
    #[schema(max_length = 120)]
    pub email: String,
    /// A UAE mobile number, +9715 and 8 digits; spaces are allowed and dropped.
    #[schema(max_length = 20, example = "+971 50 555 0199")]
    pub phone: String,
    /// Two-letter country code.
    #[schema(min_length = 2, max_length = 2, example = "IN")]
    pub nationality: String,
    /// "female" or "male".
    #[schema(example = "female")]
    pub gender: String,
    /// At least 15 years before the day of joining.
    pub birth_date: NaiveDate,
    pub branch_id: Uuid,
    pub department_id: Uuid,
    pub manager_id: Option<Uuid>,
    #[schema(min_length = 2, max_length = 80)]
    pub job_title: String,
    #[schema(min_length = 2, max_length = 80)]
    pub job_title_ar: String,
    /// The MOHRE person id, 14 digits.
    #[schema(pattern = r"^[0-9]{14}$")]
    pub person_id: String,
    #[schema(pattern = r"^[0-9]{5,12}$", example = "998877665")]
    pub labour_card_no: String,
    /// 784-YYYY-NNNNNNN-C with a matching check digit.
    #[schema(example = "784-1994-7654321-6")]
    pub emirates_id: String,
    pub join_date: NaiveDate,
    /// For UAE nationals: a code of `pension_schemes` in `/api/organisation`.
    #[serde(default)]
    pub pension_scheme: Option<String>,
    pub contract: NewContract,
    pub bank: NewBank,
}

fn money_ok(field: &str, d: Decimal) -> Result<()> {
    if d < Decimal::ZERO || d.scale() > 2 || d > Decimal::from(crate::http::MAX_AMOUNT) {
        return Err(AppError::invalid(field, "An amount from 0 to 1,000,000, with at most two decimals."));
    }
    Ok(())
}

fn contract_ok(c: &NewContract) -> Result<()> {
    money_ok("basic", c.basic)?;
    if c.basic.is_zero() {
        return Err(AppError::invalid("basic", "The basic salary cannot be 0."));
    }
    money_ok("housing", c.housing)?;
    money_ok("transport", c.transport)?;
    money_ok("other", c.other)?;
    if let Some(a) = c.air_ticket_annual {
        money_ok("air_ticket_annual", a)?;
    }
    if let Some(days) = &c.rest_days
        && (days.is_empty() || days.len() > 3 || days.iter().any(|d| !(0..=6).contains(d)))
    {
        return Err(AppError::invalid("rest_days", "One to three rest days, 0 (Monday) to 6 (Sunday)."));
    }
    if c.note.trim().chars().count() > 200 {
        return Err(AppError::invalid("note", "At most 200 characters."));
    }
    Ok(())
}

/// Like [`trimmed`], on one line: names and labels stand in tables, letters and files.
fn line(field: &str, s: &str, min: usize, max: usize) -> Result<String> {
    let t = trimmed(field, s, min, max)?;
    if t.chars().any(char::is_control) {
        return Err(AppError::invalid(field, "Without line breaks and tabs."));
    }
    Ok(t)
}

/// A day that can be meant: "0026-12-20" is a slip of the finger in a date field, and it would be calculated with.
fn near(field: &str, day: NaiveDate, today: NaiveDate) -> Result<()> {
    if day.year() < 1950 || day > today + chrono::Days::new(3_660) {
        return Err(AppError::invalid(field, "A day from 1950 on and at most ten years ahead."));
    }
    Ok(())
}

/// The youngest that the UAE lets work (Federal Decree-Law No. 33 of 2021, Art. 5).
const YOUNGEST: u32 = 15;

fn trimmed(field: &str, s: &str, min: usize, max: usize) -> Result<String> {
    let t = s.trim();
    let n = t.chars().count();
    if n < min || n > max {
        return Err(AppError::invalid(field, format!("{min} to {max} characters.")));
    }
    Ok(t.to_owned())
}

/// The account as it is stored: the IBAN without spaces, its check digits and the routing code checked.
pub(super) fn checked_bank(b: &NewBank) -> Result<NewBank> {
    let iban = b.iban.replace(' ', "").to_uppercase();
    if !iban.starts_with("AE") || !ids::iban_valid(&iban) {
        return Err(AppError::invalid("iban", "A UAE IBAN (AE and 21 digits) whose check digits match."));
    }
    let routing_code = b.routing_code.trim().to_owned();
    if !ids::routing_code_valid(&routing_code) {
        return Err(AppError::invalid("routing_code", "The bank's routing code has 9 digits."));
    }
    Ok(NewBank { bank_name: line("bank_name", &b.bank_name, 2, 80)?, iban, routing_code })
}

/// Refuses a month in which the employee is not employed.
async fn employed_in(db: &mut sqlx::PgConnection, employee: Uuid, month: Period, field: &str) -> Result<()> {
    let e = sqlx::query!("SELECT join_date, last_day FROM employees WHERE id = $1", employee)
        .fetch_optional(&mut *db)
        .await?
        .ok_or_else(AppError::not_found)?;
    if month.end() < e.join_date || e.last_day.is_some_and(|l| l < month.start()) {
        return Err(AppError::invalid(field, "The employee is not employed in this month."));
    }
    Ok(())
}

/// A new employee with a first contract and a bank account. Identifiers are checked: IBAN check digits, the
/// Emirates ID check digit, the 14-digit person id of MOHRE, the 9-digit routing code of the bank.
#[utoipa::path(post, path = "/api/employees", tag = "people", security(("bearer" = [])), request_body = NewEmployee,
    responses((status = 201, body = Created), (status = 409, body = Problem), (status = 422, body = Problem)))]
pub async fn create(State(state): State<AppState>, caller: Caller, Json(e): Json<NewEmployee>) -> Result<(StatusCode, Json<Created>)> {
    caller.need(&[Role::Hr])?;
    let name = line("name", &e.name, 2, 80)?;
    let name_ar = line("name_ar", &e.name_ar, 2, 80)?;
    let email = e.email.trim().to_lowercase();
    if !users::email_ok(&email) {
        return Err(AppError::invalid("email", "This does not look like an email address."));
    }
    // Stored without the spaces that people type: "+971 50 555 0199" becomes "+971505550199".
    let phone: String = e.phone.chars().filter(|c| !c.is_whitespace()).collect();
    if !ids::mobile_valid(&phone) {
        return Err(AppError::invalid("phone", "A UAE mobile number: +9715 and 8 digits."));
    }
    let nationality = e.nationality.trim().to_uppercase();
    if nationality.len() != 2 || !nationality.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(AppError::invalid("nationality", "A two-letter country code, like IN or AE."));
    }
    if !matches!(e.gender.as_str(), "female" | "male") {
        return Err(AppError::invalid("gender", "female or male"));
    }
    if !ids::person_id_valid(e.person_id.trim()) {
        return Err(AppError::invalid("person_id", "The MOHRE person id has 14 digits."));
    }
    let labour_card_no = e.labour_card_no.trim();
    if !(5..=12).contains(&labour_card_no.len()) || !labour_card_no.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AppError::invalid("labour_card_no", "The labour card number has 5 to 12 digits."));
    }
    if !ids::emirates_id_valid(e.emirates_id.trim()) {
        return Err(AppError::invalid("emirates_id", "784-YYYY-NNNNNNN-C, and the check digit has to match."));
    }
    let bank = checked_bank(&e.bank)?;
    let uae_national = nationality == "AE";
    if e.pension_scheme.is_some() && !uae_national {
        return Err(AppError::invalid("pension_scheme", "Only UAE nationals have a pension scheme here."));
    }
    near("join_date", e.join_date, state.config.today())?;
    if e.birth_date.year() < 1900 || e.join_date.years_since(e.birth_date).is_none_or(|years| years < YOUNGEST) {
        return Err(AppError::invalid("birth_date", "At least 15 years old on the day of joining."));
    }
    contract_ok(&e.contract)?;
    if e.contract.effective_from != e.join_date {
        return Err(AppError::invalid("contract", "The first contract starts on the day of joining."));
    }
    let mut tx = state.db.begin().await?;
    if uae_national {
        // Without a known scheme every payslip would leave the contributions out.
        let sets = payroll::rule_sets(&mut tx).await?;
        let schemes = sets.last().map(|s| &s.pension);
        if !e.pension_scheme.as_ref().is_some_and(|code| schemes.is_some_and(|all| all.contains_key(code))) {
            return Err(AppError::invalid("pension_scheme", "A UAE national needs one of the pension schemes of the rule set."));
        }
    }
    // Two people hired at the same moment: one after the other, so that each gets the next number.
    sqlx::query("SELECT pg_advisory_xact_lock(7240118)").execute(&mut *tx).await?;
    let next_no = sqlx::query_scalar!(
        r#"SELECT coalesce(max(substring(employee_no from 4)::int), 1000) + 1 AS "n!" FROM employees WHERE employee_no ~ '^QEF[0-9]+$'"#
    )
    .fetch_one(&mut *tx)
    .await?;
    let id = Uuid::now_v7();
    sqlx::query!(
        "INSERT INTO employees (id, employee_no, name, name_ar, email, phone, nationality, uae_national, gender, birth_date, branch_id,
                                department_id, manager_id, job_title, job_title_ar, person_id, labour_card_no, emirates_id, join_date,
                                probation_end, pension_scheme)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, ($19::date + interval '6 months' - interval '1 day')::date, $20)",
        id,
        format!("QEF{next_no}"),
        name,
        name_ar,
        email,
        phone,
        nationality,
        uae_national,
        e.gender,
        e.birth_date,
        e.branch_id,
        e.department_id,
        e.manager_id,
        line("job_title", &e.job_title, 2, 80)?,
        line("job_title_ar", &e.job_title_ar, 2, 80)?,
        e.person_id.trim(),
        labour_card_no,
        e.emirates_id.trim(),
        e.join_date,
        e.pension_scheme
    )
    .execute(&mut *tx)
    .await?;
    insert_contract(&mut tx, &caller, id, 1, &e.contract).await?;
    sqlx::query!(
        "INSERT INTO bank_accounts (employee_id, bank_name, iban, routing_code) VALUES ($1, $2, $3, $4)",
        id,
        bank.bank_name,
        bank.iban,
        bank.routing_code
    )
    .execute(&mut *tx)
    .await?;
    runs::touch(&mut tx, &caller, id, e.join_date, NaiveDate::MAX, "New employee").await?;
    audit::record(&mut *tx, &caller, "employee.create", "employee", &id.to_string(), Some(id), json!({ "join_date": e.join_date })).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(Created { id })))
}

async fn insert_contract(tx: &mut sqlx::PgConnection, caller: &Caller, employee: Uuid, version: i32, c: &NewContract) -> Result<Uuid> {
    let id = Uuid::now_v7();
    sqlx::query!(
        "INSERT INTO contracts (id, employee_id, version, effective_from, basic, housing, transport, other, rest_days, air_ticket_annual, note, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
        id,
        employee,
        version,
        c.effective_from,
        c.basic,
        c.housing,
        c.transport,
        c.other,
        &c.rest_days.clone().unwrap_or_else(|| vec![6]),
        c.air_ticket_annual.unwrap_or(Decimal::ZERO),
        c.note.trim(),
        caller.id
    )
    .execute(&mut *tx)
    .await?;
    Ok(id)
}

/// A new version of the contract from a day on. A day in a locked month becomes a correction in the next run.
#[utoipa::path(post, path = "/api/employees/{id}/contracts", tag = "people", security(("bearer" = [])), params(("id" = Uuid, Path)), request_body = NewContract,
    responses((status = 201, body = Created), (status = 409, body = Problem), (status = 422, body = Problem)))]
pub async fn add_contract(
    State(state): State<AppState>,
    caller: Caller,
    Path(id): Path<Uuid>,
    Json(c): Json<NewContract>,
) -> Result<(StatusCode, Json<Created>)> {
    caller.need(&[Role::Hr])?;
    if caller.owns(id) {
        return Err(runs::own_record());
    }
    contract_ok(&c)?;
    near("effective_from", c.effective_from, state.config.today())?;
    let mut tx = state.db.begin().await?;
    let last = sqlx::query!("SELECT id, version, effective_from, rest_days, air_ticket_annual FROM contracts WHERE employee_id = $1 ORDER BY version DESC LIMIT 1 FOR UPDATE", id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(AppError::not_found)?;
    if c.effective_from <= last.effective_from {
        return Err(AppError::invalid("effective_from", format!("A new version starts after {}.", last.effective_from)));
    }
    let c = NewContract {
        rest_days: c.rest_days.clone().or(Some(last.rest_days)),
        air_ticket_annual: c.air_ticket_annual.or(Some(last.air_ticket_annual)),
        ..c
    };
    sqlx::query!("UPDATE contracts SET effective_to = $2 WHERE id = $1", last.id, c.effective_from.pred_opt().unwrap_or(c.effective_from))
        .execute(&mut *tx)
        .await?;
    let new_id = insert_contract(&mut tx, &caller, id, last.version + 1, &c).await?;
    let effects = runs::touch(&mut tx, &caller, id, c.effective_from, NaiveDate::MAX, "Contract changed").await?;
    let corrections = effects.iter().filter(|e| matches!(e, runs::Effect::Correction)).count();
    audit::record(
        &mut *tx,
        &caller,
        "contract.add",
        "employee",
        &id.to_string(),
        Some(id),
        json!({ "version": last.version + 1, "effective_from": c.effective_from, "corrections": corrections }),
    )
    .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(Created { id: new_id })))
}

#[derive(Deserialize, ToSchema)]
pub struct NewExit {
    pub last_day: NaiveDate,
    #[schema(min_length = 3, max_length = 200)]
    pub reason: String,
}

/// The last day of employment. The run of that month pays the final settlement.
#[utoipa::path(post, path = "/api/employees/{id}/exit", tag = "people", security(("bearer" = [])), params(("id" = Uuid, Path)), request_body = NewExit,
    responses((status = 204), (status = 409, body = Problem), (status = 422, body = Problem)))]
pub async fn exit(State(state): State<AppState>, caller: Caller, Path(id): Path<Uuid>, Json(x): Json<NewExit>) -> Result<StatusCode> {
    caller.need(&[Role::Hr])?;
    if caller.owns(id) {
        return Err(runs::own_record());
    }
    let reason = trimmed("reason", &x.reason, 3, 200)?;
    near("last_day", x.last_day, state.config.today())?;
    let mut tx = state.db.begin().await?;
    let e = sqlx::query!("SELECT join_date, last_day FROM employees WHERE id = $1 FOR UPDATE", id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(AppError::not_found)?;
    if x.last_day < e.join_date {
        return Err(AppError::invalid("last_day", "The last day comes before joining."));
    }
    // When the last day moves to a later one, the month of the old one is no longer the month of the settlement.
    let from = e.last_day.map_or(x.last_day, |old| old.min(x.last_day));
    runs::touch(&mut tx, &caller, id, from, NaiveDate::MAX, "Employment ends").await?;
    sqlx::query!("UPDATE employees SET last_day = $2, exit_reason = $3 WHERE id = $1", id, x.last_day, reason).execute(&mut *tx).await?;
    audit::record(
        &mut *tx,
        &caller,
        "employee.exit",
        "employee",
        &id.to_string(),
        Some(id),
        json!({ "last_day": x.last_day, "reason": reason }),
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, ToSchema)]
pub struct NewTime {
    pub date: NaiveDate,
    pub kind: TimeKind,
    #[serde(deserialize_with = "crate::http::money")]
    #[schema(value_type = String, pattern = r"^[0-9]{1,2}(\.[0-9]{1,2})?$", example = "1.50")]
    pub hours: Decimal,
    #[serde(default)]
    #[schema(max_length = 200)]
    pub note: String,
}

/// Overtime, rest-day or holiday work, or a day of unpaid absence.
#[utoipa::path(post, path = "/api/employees/{id}/time", tag = "people", security(("bearer" = [])), params(("id" = Uuid, Path)), request_body = NewTime,
    responses((status = 201, body = Created), (status = 409, body = Problem), (status = 422, body = Problem)))]
pub async fn add_time(
    State(state): State<AppState>,
    caller: Caller,
    Path(id): Path<Uuid>,
    Json(t): Json<NewTime>,
) -> Result<(StatusCode, Json<Created>)> {
    caller.need(&[Role::Hr])?;
    if caller.owns(id) {
        return Err(runs::own_record());
    }
    if t.hours < Decimal::ZERO
        || t.hours > Decimal::from(16)
        || t.hours.scale() > 2
        || (t.kind != TimeKind::UnpaidAbsence && t.hours.is_zero())
    {
        return Err(AppError::invalid("hours", "Hours above 0 and up to 16."));
    }
    let kind = serde_json::to_value(t.kind).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
    let note = t.note.trim();
    if note.chars().count() > 200 {
        return Err(AppError::invalid("note", "At most 200 characters."));
    }
    let latest = payroll::latest_time_entry(state.config.today());
    if t.date > latest {
        return Err(AppError::invalid("date", format!("Not later than {latest}, the end of next month.")));
    }
    let mut tx = state.db.begin().await?;
    // The employee row is locked: two entries of one day at the same moment are added up one after the other.
    let e = sqlx::query!("SELECT join_date, last_day FROM employees WHERE id = $1 FOR UPDATE", id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(AppError::not_found)?;
    if t.date < e.join_date || e.last_day.is_some_and(|l| t.date > l) {
        return Err(AppError::invalid("date", "The employee is not employed on this day."));
    }
    let recorded = if t.kind == TimeKind::UnpaidAbsence { Decimal::ZERO } else { payroll::hours_on(&mut tx, id, t.date).await? };
    if recorded + t.hours > payroll::HOURS_A_DAY {
        return Err(AppError::invalid("hours", format!("A day has 24 hours, and {recorded} are recorded for this one already.")));
    }
    runs::touch(&mut tx, &caller, id, t.date, t.date, "Time recorded").await?;
    let new_id = Uuid::now_v7();
    sqlx::query!(
        "INSERT INTO time_entries (id, employee_id, work_date, kind, hours, note) VALUES ($1, $2, $3, $4, $5, $6)",
        new_id,
        id,
        t.date,
        kind,
        t.hours,
        note
    )
    .execute(&mut *tx)
    .await?;
    audit::record(
        &mut *tx,
        &caller,
        "time.add",
        "employee",
        &id.to_string(),
        Some(id),
        json!({ "date": t.date, "kind": kind, "hours": t.hours }),
    )
    .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(Created { id: new_id })))
}

#[derive(Deserialize, ToSchema)]
pub struct NewItem {
    pub category: Category,
    #[schema(min_length = 2, max_length = 80)]
    pub label: String,
    /// The English label when left out.
    #[serde(default)]
    #[schema(max_length = 80)]
    pub label_ar: String,
    #[serde(deserialize_with = "crate::http::money")]
    #[schema(value_type = String, pattern = r"^[0-9]{1,7}(\.[0-9]{1,2})?$", example = "4500.00")]
    pub amount: Decimal,
    pub start_period: Period,
    #[serde(default)]
    pub end_period: Option<Period>,
    #[serde(default)]
    pub recurring: bool,
}

async fn first_open_period(db: &mut sqlx::PgConnection) -> Result<Option<Period>> {
    Ok(sqlx::query_scalar!("SELECT max(period) FROM payroll_runs WHERE status IN ('approved', 'paid', 'locked')")
        .fetch_one(&mut *db)
        .await?
        .map(|p| Period::of(p).next()))
}

/// A one-off or recurring earning or deduction.
#[utoipa::path(post, path = "/api/employees/{id}/items", tag = "people", security(("bearer" = [])), params(("id" = Uuid, Path)), request_body = NewItem,
    responses((status = 201, body = Created), (status = 409, body = Problem), (status = 422, body = Problem)))]
pub async fn add_item(
    State(state): State<AppState>,
    caller: Caller,
    Path(id): Path<Uuid>,
    Json(i): Json<NewItem>,
) -> Result<(StatusCode, Json<Created>)> {
    caller.need(&[Role::Hr])?;
    if caller.owns(id) {
        return Err(runs::own_record());
    }
    money_ok("amount", i.amount)?;
    if i.amount.is_zero() {
        return Err(AppError::invalid("amount", "The amount cannot be 0."));
    }
    if matches!(i.category, Category::Advance) {
        return Err(AppError::invalid("category", "An advance is entered as an advance, with its instalment."));
    }
    let label = line("label", &i.label, 2, 80)?;
    let label_ar = if i.label_ar.trim().is_empty() { label.clone() } else { line("label_ar", &i.label_ar, 2, 80)? };
    near("start_period", i.start_period.start(), state.config.today())?;
    if i.end_period.is_some_and(|e| e < i.start_period) {
        return Err(AppError::invalid("end_period", "The last month comes before the first."));
    }
    let mut tx = state.db.begin().await?;
    if first_open_period(&mut tx).await?.is_some_and(|o| i.start_period < o) {
        return Err(AppError::conflict("closed_month", "That month is approved or closed. Put the item in the current month."));
    }
    employed_in(&mut tx, id, i.start_period, "start_period").await?;
    runs::touch(&mut tx, &caller, id, i.start_period.start(), i.end_period.map_or(i.start_period.end(), |e| e.end()), "Pay item").await?;
    let new_id = Uuid::now_v7();
    sqlx::query!(
        "INSERT INTO pay_items (id, employee_id, category, label, label_ar, amount, start_period, end_period, recurring, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        new_id,
        id,
        i.category.code(),
        label,
        label_ar,
        i.amount,
        i.start_period.start(),
        i.end_period.map(|p| p.start()),
        i.recurring,
        caller.id
    )
    .execute(&mut *tx)
    .await?;
    audit::record(
        &mut *tx,
        &caller,
        "item.add",
        "employee",
        &id.to_string(),
        Some(id),
        json!({ "category": i.category.code(), "amount": i.amount, "from": i.start_period }),
    )
    .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(Created { id: new_id })))
}

#[derive(Deserialize, ToSchema)]
pub struct NewAdvance {
    #[serde(deserialize_with = "crate::http::money")]
    #[schema(value_type = String, pattern = r"^[0-9]{1,7}(\.[0-9]{1,2})?$", example = "4500.00")]
    pub principal: Decimal,
    #[serde(deserialize_with = "crate::http::money")]
    #[schema(value_type = String, pattern = r"^[0-9]{1,7}(\.[0-9]{1,2})?$", example = "4500.00")]
    pub instalment: Decimal,
    pub first_period: Period,
    pub granted_on: NaiveDate,
    #[serde(default)]
    #[schema(max_length = 200)]
    pub note: String,
}

/// A salary advance, recovered in monthly instalments within the limits on deductions.
#[utoipa::path(post, path = "/api/employees/{id}/advances", tag = "people", security(("bearer" = [])), params(("id" = Uuid, Path)), request_body = NewAdvance,
    responses((status = 201, body = Created), (status = 409, body = Problem), (status = 422, body = Problem)))]
pub async fn add_advance(
    State(state): State<AppState>,
    caller: Caller,
    Path(id): Path<Uuid>,
    Json(a): Json<NewAdvance>,
) -> Result<(StatusCode, Json<Created>)> {
    caller.need(&[Role::Hr])?;
    if caller.owns(id) {
        return Err(runs::own_record());
    }
    money_ok("principal", a.principal)?;
    money_ok("instalment", a.instalment)?;
    if a.principal.is_zero() || a.instalment.is_zero() || a.instalment > a.principal {
        return Err(AppError::invalid("instalment", "An instalment above 0 and not more than the advance."));
    }
    if a.note.trim().chars().count() > 200 {
        return Err(AppError::invalid("note", "At most 200 characters."));
    }
    near("first_period", a.first_period.start(), state.config.today())?;
    near("granted_on", a.granted_on, state.config.today())?;
    let mut tx = state.db.begin().await?;
    if first_open_period(&mut tx).await?.is_some_and(|o| a.first_period < o) {
        return Err(AppError::conflict("closed_month", "Recovery starts in an open month."));
    }
    employed_in(&mut tx, id, a.first_period, "first_period").await?;
    runs::touch(&mut tx, &caller, id, a.first_period.start(), NaiveDate::MAX, "Salary advance").await?;
    let new_id = Uuid::now_v7();
    sqlx::query!(
        "INSERT INTO advances (id, employee_id, principal, instalment, first_period, granted_on, note) VALUES ($1, $2, $3, $4, $5, $6, $7)",
        new_id,
        id,
        a.principal,
        a.instalment,
        a.first_period.start(),
        a.granted_on,
        a.note.trim()
    )
    .execute(&mut *tx)
    .await?;
    audit::record(
        &mut *tx,
        &caller,
        "advance.add",
        "employee",
        &id.to_string(),
        Some(id),
        json!({ "principal": a.principal, "instalment": a.instalment }),
    )
    .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(Created { id: new_id })))
}

// ---- Leave ----

#[derive(Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
pub struct LeaveQuery {
    pub from: Option<NaiveDate>,
    pub to: Option<NaiveDate>,
    /// pending, approved, rejected or cancelled.
    pub status: Option<String>,
    pub employee: Option<Uuid>,
}

/// Leave requests between two days: the caller's own, their team's, or (HR, finance, auditor) everybody's.
#[utoipa::path(get, path = "/api/leave", tag = "leave", security(("bearer" = [])), params(LeaveQuery), responses((status = 200, body = Vec<LeaveRow>)))]
pub async fn leave_list(State(state): State<AppState>, caller: Caller, Query(q): Query<LeaveQuery>) -> Result<Json<Vec<LeaveRow>>> {
    let from = q.from.unwrap_or_else(|| state.config.today() - chrono::Days::new(60));
    let to = q.to.unwrap_or_else(|| state.config.today() + chrono::Days::new(120));
    if to < from || (to - from).num_days() > 731 {
        return Err(AppError::invalid("to", "A range of up to two years, `to` not before `from`."));
    }
    if q.status.as_deref().is_some_and(|s| !matches!(s, "pending" | "approved" | "rejected" | "cancelled")) {
        return Err(AppError::invalid("status", "One of pending, approved, rejected or cancelled."));
    }
    Ok(Json(leave::list(&state.db, &caller, from, to, q.status.as_deref(), q.employee).await?))
}

/// The caller asks for leave.
#[utoipa::path(post, path = "/api/me/leave", tag = "portal", security(("bearer" = [])), request_body = NewRequest,
    responses((status = 201, body = Created), (status = 409, body = Problem), (status = 422, body = Problem)))]
pub async fn request_leave(
    State(state): State<AppState>,
    caller: Caller,
    Json(r): Json<NewRequest>,
) -> Result<(StatusCode, Json<Created>)> {
    let employee = caller.employee_id.ok_or_else(AppError::forbidden)?;
    let id = leave::request(&state.db, &caller, employee, &r).await?;
    Ok((StatusCode::CREATED, Json(Created { id })))
}

/// HR enters leave for somebody else: most site staff have no account. It waits for a decision like any other request.
#[utoipa::path(post, path = "/api/employees/{id}/leave", tag = "leave", security(("bearer" = [])), params(("id" = Uuid, Path)), request_body = NewRequest,
    responses((status = 201, body = Created), (status = 403, body = Problem), (status = 404, body = Problem), (status = 409, body = Problem),
              (status = 422, body = Problem)))]
pub async fn enter_leave(
    State(state): State<AppState>,
    caller: Caller,
    Path(employee): Path<Uuid>,
    Json(r): Json<NewRequest>,
) -> Result<(StatusCode, Json<Created>)> {
    caller.need(&[Role::Hr])?;
    let id = leave::request(&state.db, &caller, employee, &r).await?;
    Ok((StatusCode::CREATED, Json(Created { id })))
}

#[derive(Deserialize, ToSchema)]
pub struct Decision {
    pub approve: bool,
    #[serde(default)]
    #[schema(max_length = 300)]
    pub note: String,
}

/// The manager (or HR) approves or rejects a request.
#[utoipa::path(post, path = "/api/leave/{id}/decision", tag = "leave", security(("bearer" = [])), params(("id" = Uuid, Path)), request_body = Decision,
    responses((status = 204), (status = 403, body = Problem), (status = 409, body = Problem)))]
pub async fn decide_leave(
    State(state): State<AppState>,
    caller: Caller,
    Path(id): Path<Uuid>,
    Json(d): Json<Decision>,
) -> Result<StatusCode> {
    leave::decide(&state.db, &caller, id, d.approve, &d.note).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The caller withdraws a pending request.
#[utoipa::path(post, path = "/api/me/leave/{id}/cancel", tag = "portal", security(("bearer" = [])), params(("id" = Uuid, Path)),
    responses((status = 204), (status = 409, body = Problem)))]
pub async fn cancel_leave(State(state): State<AppState>, caller: Caller, Path(id): Path<Uuid>) -> Result<StatusCode> {
    leave::cancel(&state.db, &caller, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, ToSchema)]
pub struct WithdrawNote {
    /// Why the leave did not happen.
    #[schema(min_length = 3, max_length = 300)]
    pub note: String,
}

/// HR withdraws an approved leave that did not happen. Payroll follows (stale run, or a correction of a locked month).
#[utoipa::path(post, path = "/api/leave/{id}/withdraw", tag = "leave", security(("bearer" = [])), params(("id" = Uuid, Path)), request_body = WithdrawNote,
    responses((status = 204), (status = 403, body = Problem), (status = 409, body = Problem), (status = 422, body = Problem)))]
pub async fn withdraw_leave(
    State(state): State<AppState>,
    caller: Caller,
    Path(id): Path<Uuid>,
    Json(w): Json<WithdrawNote>,
) -> Result<StatusCode> {
    leave::withdraw(&state.db, &caller, id, &w.note).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
pub struct AsOf {
    pub as_of: Option<NaiveDate>,
}

impl AsOf {
    fn day(&self, today: NaiveDate) -> Result<NaiveDate> {
        let day = self.as_of.unwrap_or(today);
        near("as_of", day, today)?;
        Ok(day)
    }
}

/// The caller's leave balance and entitlements.
#[utoipa::path(get, path = "/api/me/leave/balance", tag = "portal", security(("bearer" = [])), params(AsOf), responses((status = 200, body = Balance), (status = 404, body = Problem)))]
pub async fn my_balance(State(state): State<AppState>, caller: Caller, Query(q): Query<AsOf>) -> Result<Json<Balance>> {
    let employee = caller.employee_id.ok_or_else(AppError::not_found)?;
    let day = q.day(state.config.today())?;
    let mut conn = state.db.acquire().await?;
    Ok(Json(leave::balance(&mut conn, employee, day).await?))
}

/// An employee's leave balance.
#[utoipa::path(get, path = "/api/employees/{id}/leave/balance", tag = "leave", security(("bearer" = [])), params(("id" = Uuid, Path), AsOf),
    responses((status = 200, body = Balance), (status = 404, body = Problem)))]
pub async fn balance(State(state): State<AppState>, caller: Caller, Path(id): Path<Uuid>, Query(q): Query<AsOf>) -> Result<Json<Balance>> {
    if !caller.is_staff() && !caller.owns(id) {
        let manages = sqlx::query_scalar!(
            r#"SELECT EXISTS (SELECT 1 FROM employees WHERE id = $1 AND manager_id = $2) AS "m!""#,
            id,
            caller.employee_id
        )
        .fetch_one(&state.db)
        .await?;
        if !manages {
            return Err(AppError::not_found());
        }
    }
    let day = q.day(state.config.today())?;
    let mut conn = state.db.acquire().await?;
    Ok(Json(leave::balance(&mut conn, id, day).await?))
}

#[derive(Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
pub struct YearQuery {
    pub year: Option<i32>,
}

/// Public holidays of a year. Hijri dates are marked: they may move when the moon is sighted.
#[utoipa::path(get, path = "/api/holidays", tag = "leave", security(("bearer" = [])), params(YearQuery), responses((status = 200, body = Vec<HolidayView>)))]
pub async fn holidays(State(state): State<AppState>, _caller: Caller, Query(q): Query<YearQuery>) -> Result<Json<Vec<HolidayView>>> {
    Ok(Json(leave::holidays(&state.db, q.year.unwrap_or_else(|| chrono::Datelike::year(&state.config.today()))).await?))
}

#[derive(Deserialize, ToSchema)]
pub struct SetHoliday {
    pub holiday: HolidayView,
    /// The day it was on before, when a Hijri date moves.
    pub replaces: Option<NaiveDate>,
}

/// HR adds a holiday, or confirms or moves one.
#[utoipa::path(put, path = "/api/holidays", tag = "leave", security(("bearer" = [])), request_body = SetHoliday,
    responses((status = 204), (status = 409, body = Problem), (status = 422, body = Problem)))]
pub async fn set_holiday(State(state): State<AppState>, caller: Caller, Json(h): Json<SetHoliday>) -> Result<StatusCode> {
    near("day", h.holiday.day, state.config.today())?;
    leave::set_holiday(&state.db, &caller, &h.holiday, h.replaces).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// HR removes a holiday.
#[utoipa::path(delete, path = "/api/holidays/{day}", tag = "leave", security(("bearer" = [])), params(("day" = NaiveDate, Path)),
    responses((status = 204), (status = 404, body = Problem), (status = 409, body = Problem)))]
pub async fn remove_holiday(State(state): State<AppState>, caller: Caller, Path(day): Path<NaiveDate>) -> Result<StatusCode> {
    leave::remove_holiday(&state.db, &caller, day).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- Documents ----

#[derive(Deserialize, ToSchema)]
pub struct DocumentRequest {
    pub kind: Kind,
    /// Leave out for the caller's own.
    pub employee_id: Option<Uuid>,
    pub payslip_id: Option<Uuid>,
    #[serde(default)]
    pub lang: Lang,
}

#[derive(Serialize, ToSchema)]
pub struct JobStarted {
    pub job_id: Uuid,
}

/// Starts making a PDF: payslip, salary certificate or salary transfer letter. Poll the job for the document.
#[utoipa::path(post, path = "/api/documents", tag = "documents", security(("bearer" = [])), request_body = DocumentRequest,
    responses((status = 202, body = JobStarted), (status = 404, body = Problem), (status = 409, body = Problem), (status = 422, body = Problem)))]
pub async fn request_document(
    State(state): State<AppState>,
    caller: Caller,
    Json(r): Json<DocumentRequest>,
) -> Result<(StatusCode, Json<JobStarted>)> {
    let employee = r.employee_id.or(caller.employee_id).ok_or_else(|| AppError::invalid("employee_id", "Whose document?"))?;
    if !caller.owns(employee) && !caller.is(Role::Hr) {
        return Err(AppError::not_found());
    }
    if r.kind != Kind::Payslip {
        // The letters say "is employed" and "current salary".
        let last_day = sqlx::query_scalar!("SELECT last_day FROM employees WHERE id = $1", employee)
            .fetch_optional(&state.db)
            .await?
            .ok_or_else(AppError::not_found)?;
        if last_day.is_some_and(|l| l < state.config.today()) {
            return Err(AppError::conflict("not_employed", "This letter is about the current salary, and the employment has ended."));
        }
    }
    if let Some(p) = r.payslip_id {
        let ok = sqlx::query_scalar!(
            r#"SELECT EXISTS (SELECT 1 FROM payslips p JOIN payroll_runs r ON r.id = p.run_id
                               WHERE p.id = $1 AND p.employee_id = $2 AND ($3 OR r.status IN ('approved', 'paid', 'locked'))) AS "ok!""#,
            p,
            employee,
            caller.is(Role::Hr)
        )
        .fetch_one(&state.db)
        .await?;
        if !ok {
            return Err(AppError::not_found());
        }
    } else if r.kind == Kind::Payslip {
        return Err(AppError::invalid("payslip_id", "Which payslip?"));
    }
    let request = Request { kind: r.kind, employee_id: employee, payslip_id: r.payslip_id, lang: r.lang };
    let mut tx = state.db.begin().await?;
    let job_id = jobs::enqueue(&mut *tx, "document", json!(request), Some(caller.id)).await?;
    audit::record(
        &mut *tx,
        &caller,
        "document.request",
        "employee",
        &employee.to_string(),
        Some(employee),
        json!({ "kind": r.kind, "lang": r.lang, "job": job_id }),
    )
    .await?;
    tx.commit().await?;
    Ok((StatusCode::ACCEPTED, Json(JobStarted { job_id })))
}

#[derive(Serialize, ToSchema)]
pub struct DocumentRow {
    pub id: Uuid,
    pub kind: Kind,
    pub lang: Lang,
    pub file_name: String,
    pub sha256: String,
    pub size: i32,
    pub created_at: DateTime<Utc>,
}

/// The caller's own documents, the newest 50. A payslip that HR printed before its run was approved is not among them.
#[utoipa::path(get, path = "/api/me/documents", tag = "portal", security(("bearer" = [])), responses((status = 200, body = Vec<DocumentRow>)))]
pub async fn my_documents(State(state): State<AppState>, caller: Caller) -> Result<Json<Vec<DocumentRow>>> {
    let Some(employee) = caller.employee_id else { return Ok(Json(Vec::new())) };
    Ok(Json(
        sqlx::query!(
            r#"SELECT d.id, d.kind, d.lang, d.file_name, d.sha256, length(d.bytes) AS "size!", d.created_at
                 FROM documents d LEFT JOIN payslips p ON p.id = d.payslip_id LEFT JOIN payroll_runs r ON r.id = p.run_id
                WHERE d.employee_id = $1
                  AND (d.kind <> 'payslip' OR (r.status IN ('approved', 'paid', 'locked') AND d.created_at >= r.approved_at))
                ORDER BY d.created_at DESC LIMIT 50"#,
            employee
        )
        .fetch_all(&state.db)
        .await?
        .into_iter()
        .filter_map(|d| {
            Some(DocumentRow {
                id: d.id,
                kind: serde_json::from_value(json!(d.kind)).ok()?,
                lang: if d.lang == "ar" { Lang::Ar } else { Lang::En },
                file_name: d.file_name,
                sha256: d.sha256,
                size: d.size,
                created_at: d.created_at,
            })
        })
        .collect(),
    ))
}

/// A PDF. The owner, or HR, finance and auditors (logged). The owner does not get a payslip that HR printed before its
/// run was approved; finance and auditors do not get a salary transfer letter, which holds the whole account number.
#[utoipa::path(get, path = "/api/documents/{id}", tag = "documents", security(("bearer" = [])), params(("id" = Uuid, Path)),
    responses((status = 200, content_type = "application/pdf", body = Vec<u8>), (status = 404, body = Problem)))]
pub async fn download_document(State(state): State<AppState>, caller: Caller, Path(id): Path<Uuid>) -> Result<Response> {
    let d = sqlx::query!(
        r#"SELECT d.employee_id, d.kind, d.file_name, d.bytes,
                  coalesce(d.kind <> 'payslip' OR (r.status IN ('approved', 'paid', 'locked') AND d.created_at >= r.approved_at), false)
                      AS "released!"
             FROM documents d LEFT JOIN payslips p ON p.id = d.payslip_id LEFT JOIN payroll_runs r ON r.id = p.run_id
            WHERE d.id = $1"#,
        id
    )
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    let whole_account = d.kind == Kind::SalaryTransferLetter.code();
    let as_staff = if whole_account { caller.is(Role::Hr) } else { caller.is_staff() };
    if !as_staff && !(caller.owns(d.employee_id) && d.released) {
        return Err(AppError::not_found());
    }
    audit::salary_read(&state.db, &caller, "document", &id.to_string(), Some(d.employee_id), json!({ "file_name": d.file_name })).await?;
    Ok(attachment("application/pdf", &d.file_name, d.bytes))
}

// ---- End of service ----

#[derive(Deserialize, ToSchema)]
pub struct WhatIf {
    /// Leave out for the caller's own.
    pub employee_id: Option<Uuid>,
    pub last_day: NaiveDate,
}

#[derive(Serialize, ToSchema)]
pub struct EndOfService {
    pub employee_id: Uuid,
    pub name: Text,
    pub join_date: NaiveDate,
    pub last_day: NaiveDate,
    pub service: Text,
    pub gratuity: Gratuity,
    #[schema(value_type = String)]
    pub leave_balance_days: Decimal,
    pub settlement: Settlement,
    /// The last month's payslip as it would be, line by line.
    pub lines: Vec<Line>,
    pub rule_set: String,
    /// Final dues are paid within this many days of the last day.
    pub pay_within_days: u32,
}

/// "What if I leave on this day": gratuity, unused leave, the last salary and what is still owed.
#[utoipa::path(post, path = "/api/eos/estimate", tag = "end of service", security(("bearer" = [])), request_body = WhatIf,
    responses((status = 200, body = EndOfService), (status = 404, body = Problem), (status = 422, body = Problem)))]
pub async fn what_if(State(state): State<AppState>, caller: Caller, Json(w): Json<WhatIf>) -> Result<Json<EndOfService>> {
    let employee = w.employee_id.or(caller.employee_id).ok_or_else(|| AppError::invalid("employee_id", "Whose service?"))?;
    if !caller.owns(employee) && !caller.is(Role::Hr) && !caller.is(Role::Finance) && !caller.is(Role::Auditor) {
        return Err(AppError::not_found());
    }
    let mut conn = state.db.acquire().await?;
    let e = sqlx::query!("SELECT name, name_ar, join_date, last_day FROM employees WHERE id = $1", employee)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(AppError::not_found)?;
    if w.last_day < e.join_date {
        return Err(AppError::invalid("last_day", "The day is before joining."));
    }
    if e.last_day.is_some_and(|l| w.last_day > l) {
        return Err(AppError::invalid("last_day", "The employment ends before this day."));
    }
    if w.last_day > state.config.today() + chrono::Days::new(3660) {
        return Err(AppError::invalid("last_day", "At most ten years ahead."));
    }
    let period = Period::of(w.last_day);
    let sets = payroll::rule_sets(&mut conn).await?;
    let rules = payroll::in_force(&sets, period)?.clone();
    let not_employed = || AppError::conflict("not_employed", "Not employed in that month.");
    let loaded = payroll::load_leaving(&mut conn, &sets, employee, w.last_day).await?.ok_or_else(not_employed)?;
    let mut input = loaded.input;
    let exit = input.exit.clone().ok_or_else(not_employed)?;
    input.previous = None;
    let slip = payslip::calculate(&rules, &input);
    let basic =
        input.contracts.iter().filter(|c| c.covers(w.last_day)).max_by_key(|c| c.effective_from).map(|c| c.basic).unwrap_or_default();
    let uae_national = input.uae_national;
    let gratuity = ratib_engine::gratuity::gratuity(
        &rules,
        &ratib_engine::gratuity::GratuityInput {
            join_date: e.join_date,
            last_day: w.last_day,
            last_basic: basic,
            unpaid_days: exit.service_unpaid_days,
            uae_national,
        },
    );
    audit::salary_read(&state.db, &caller, "eos", &employee.to_string(), Some(employee), json!({ "last_day": w.last_day })).await?;
    Ok(Json(EndOfService {
        employee_id: employee,
        name: Text::new(e.name, e.name_ar),
        join_date: e.join_date,
        last_day: w.last_day,
        service: ratib_engine::gratuity::describe_service(e.join_date, w.last_day),
        gratuity,
        leave_balance_days: exit.leave_balance_days,
        settlement: Settlement::of(&slip),
        lines: slip.lines.into_iter().filter(|l| l.section != payslip::Section::Employer).collect(),
        rule_set: rules.id.clone(),
        pay_within_days: rules.wps.final_dues_days.value,
    }))
}
