//! CSV imports of attendance and overtime, and of one-off earnings and deductions. Every row is checked with the
//! rules of the forms (limits, employment, own pay, approved months, double entries); if one row is wrong, nothing is
//! imported and every problem is reported with its line of the file and its column. The same file is applied once.

use crate::{
    audit,
    auth::{Caller, Role},
    error::{AppError, Result},
    http::parse_money,
    jobs,
    payroll::{self, parse_kind},
    runs::{self, Status},
};
use chrono::NaiveDate;
use ratib_engine::{
    Period, Text,
    payslip::{Category, TimeKind},
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    str::FromStr,
};
use utoipa::ToSchema;
use uuid::Uuid;

pub const TIME_HEADER: [&str; 5] = ["employee_no", "date", "kind", "hours", "note"];
pub const ITEMS_HEADER: [&str; 6] = ["employee_no", "period", "category", "label", "amount", "label_ar"];
/// Rows of one file at most.
pub const MAX_ROWS: usize = 5_000;
/// Problems kept of one file. A file with more is wrong as a whole; the last line says how many there are.
const MAX_PROBLEMS: usize = 500;
/// Characters of a wrong cell that are shown.
const MAX_VALUE: usize = 80;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ImportKind {
    /// Overtime, night overtime, rest-day and public-holiday work, unpaid absence.
    Time,
    /// One-off earnings and deductions of a month.
    Items,
}

#[derive(Clone, Debug, Serialize, Deserialize, ToSchema)]
pub struct RowProblem {
    /// The line of the file (1 is the header, blank lines count); 0 is the whole file.
    pub row: usize,
    pub column: String,
    pub value: String,
    pub message: Text,
}

/// The line where a record starts. The reader gives the place where it started to look, which is before the blank
/// lines that it skipped: those are counted here.
fn line_of(content: &[u8], at: &csv::Position) -> usize {
    let mut line = at.line() as usize;
    let mut i = usize::try_from(at.byte()).unwrap_or(usize::MAX);
    while let Some(&b) = content.get(i) {
        match b {
            b'\n' => line += 1,
            b'\r' => {}
            _ => break,
        }
        i += 1;
    }
    line
}

fn problem(row: usize, column: &str, value: &str, en: impl Into<String>, ar: impl Into<String>) -> RowProblem {
    let value = match value.char_indices().nth(MAX_VALUE) {
        Some((end, _)) => format!("{}…", &value[..end]),
        None => value.to_owned(),
    };
    RowProblem { row, column: column.into(), value, message: Text::new(en, ar) }
}

/// The line of the first character that could not be read. A browser (and every program that reads "UTF-8") puts
/// U+FFFD in its place, so a name in another encoding would be posted as "???".
fn unreadable_line(content: &str) -> Option<usize> {
    let at = content.find('\u{fffd}')?;
    Some(content[..at].matches('\n').count() + 1)
}

/// A label is one line: it stands in tables, on the payslip and in CSV files.
fn one_line(s: &str) -> bool {
    !s.chars().any(char::is_control)
}

/// Queues an import. The file is kept as it was sent; the worker checks and applies it. The same file (same kind,
/// same bytes) that is queued or applied already is refused with 409 `imported_before`: a double click, or the same
/// file sent twice, never posts twice.
pub async fn queue(db: &PgPool, caller: &Caller, kind: ImportKind, file_name: &str, content: &str) -> Result<(Uuid, Uuid)> {
    caller.need(&[Role::Hr])?;
    if content.len() > 2_000_000 {
        return Err(AppError::invalid("content", "The file is larger than 2 MB."));
    }
    if content.trim().is_empty() {
        return Err(AppError::invalid("content", "The file is empty."));
    }
    let file_name = file_name.trim();
    if file_name.is_empty() || file_name.chars().count() > 200 {
        return Err(AppError::invalid("file_name", "A file name of 1 to 200 characters."));
    }
    let hash = hex::encode(Sha256::digest(content.as_bytes()));
    let id = Uuid::now_v7();
    let mut tx = db.begin().await?;
    sqlx::query!(
        "INSERT INTO imports (id, kind, file_name, content, content_hash, created_by) VALUES ($1, $2, $3, $4, $5, $6)",
        id,
        if kind == ImportKind::Time { "time" } else { "items" },
        file_name,
        content,
        hash,
        caller.id
    )
    .execute(&mut *tx)
    .await?;
    let job = jobs::enqueue(&mut *tx, "import", json!({ "import_id": id }), Some(caller.id)).await?;
    audit::record(&mut *tx, caller, "import.queue", "import", &id.to_string(), None, json!({ "kind": kind, "file_name": file_name }))
        .await?;
    tx.commit().await?;
    Ok((id, job))
}

#[derive(Serialize, ToSchema)]
pub struct Applied {
    pub status: String,
    pub rows: usize,
    pub problems: usize,
}

struct Staff {
    id: Uuid,
    join_date: NaiveDate,
    last_day: Option<NaiveDate>,
}

enum Row {
    Time { line: usize, employee: Uuid, date: NaiveDate, kind_code: String, hours: Decimal, note: String },
    Item { line: usize, employee: Uuid, period: Period, category: Category, label: String, label_ar: String, amount: Decimal },
}

/// The strict reading of the forms: digits, a dot and at most two decimals. "1,5" (a decimal comma) and "1,000"
/// (a thousands separator) are refused, never guessed.
fn amount(s: &str) -> Option<Decimal> {
    parse_money(s.trim())
}

/// Checks every row; applies all of them in one transaction, or none.
pub async fn apply(db: &PgPool, id: Uuid, today: NaiveDate) -> Result<Applied> {
    let mut tx = db.begin().await?;
    let imp = sqlx::query!(
        r#"SELECT kind, content, status, created_by, rows, jsonb_array_length(problems) AS "problems!" FROM imports WHERE id = $1 FOR UPDATE"#,
        id
    )
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(AppError::not_found)?;
    if imp.status != "queued" {
        // Done already: the worker before this one stopped between the import and its job.
        return Ok(Applied { status: imp.status, rows: imp.rows as usize, problems: imp.problems as usize });
    }
    let kind = if imp.kind == "time" { ImportKind::Time } else { ImportKind::Items };
    let staff: HashMap<String, Staff> = sqlx::query!("SELECT id, employee_no, join_date, last_day FROM employees")
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .map(|e| (e.employee_no, Staff { id: e.id, join_date: e.join_date, last_day: e.last_day }))
        .collect();
    let runs: HashMap<Period, Status> = sqlx::query!("SELECT period, status FROM payroll_runs")
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .map(|r| (Period::of(r.period), Status::parse(&r.status)))
        .collect();
    let open_from = runs.iter().filter(|(_, s)| matches!(s, Status::Paid | Status::Locked | Status::Approved)).map(|(p, _)| p.next()).max();

    let sender = imp.created_by.ok_or_else(|| AppError::conflict("no_user", "An import needs the person who sent it."))?;
    let caller = match crate::auth::caller_by_id(&mut tx, sender).await {
        Ok(caller) if caller.is(Role::Hr) => caller,
        // The rights of now count, not those of the moment when the file was sent.
        Ok(_) | Err(AppError::Problem(_)) => {
            let left = problem(
                0,
                "file",
                "",
                "The person who sent this file is no longer in HR. Somebody else has to send it.",
                "لم يعد مرسل هذا الملف في الموارد البشرية. يجب أن يرسله شخص آخر.",
            );
            return reject(tx, id, 0, vec![left]).await;
        }
        Err(e) => return Err(e),
    };
    if let Some(line) = unreadable_line(&imp.content) {
        let encoding = problem(
            line,
            "file",
            "",
            "This file is not UTF-8: some characters cannot be read. Save it as \"CSV UTF-8\" and send it again.",
            "هذا الملف ليس بترميز UTF-8 وفيه حروف لا يمكن قراءتها. احفظه بصيغة CSV UTF-8 وأرسله من جديد.",
        );
        return reject(tx, id, 0, vec![encoding]).await;
    }
    let mut problems = Vec::new();
    let mut rows = Vec::new();
    let mut reader = csv::ReaderBuilder::new().trim(csv::Trim::All).flexible(true).from_reader(imp.content.as_bytes());
    let expected: &[&str] = if kind == ImportKind::Time { &TIME_HEADER } else { &ITEMS_HEADER };
    match reader.headers() {
        Ok(h) => {
            let got: Vec<&str> = h.iter().collect();
            let needed = if kind == ImportKind::Time { 4 } else { 5 };
            if got.len() < needed || got[..needed] != expected[..needed] {
                problems.push(problem(
                    1,
                    "header",
                    &got.join(","),
                    format!("The first line must be: {}", expected.join(",")),
                    format!("يجب أن يكون السطر الأول: {}", expected.join(",")),
                ));
            }
        }
        Err(e) => problems.push(problem(1, "header", "", format!("Not a CSV file: {e}"), "ليس ملف CSV.")),
    }
    let mut seen = HashSet::new();
    let mut seen_items = HashSet::new();
    if problems.is_empty() {
        let mut count = 0;
        for record in reader.records() {
            let record = match record {
                Ok(r) => r,
                Err(e) => {
                    let line = e.position().map_or(0, |p| line_of(imp.content.as_bytes(), p));
                    problems.push(problem(line, "row", "", format!("Cannot read this line: {e}"), "تعذرت قراءة هذا السطر."));
                    continue;
                }
            };
            // The line in the file, as an editor shows it: blank lines that the reader skips still count.
            let n = record.position().map_or(0, |p| line_of(imp.content.as_bytes(), p));
            count += 1;
            if count > MAX_ROWS {
                // First, before what is wrong in its lines: the file has to be split anyway.
                let too_long = problem(
                    0,
                    "file",
                    "",
                    format!("At most {MAX_ROWS} rows in one file."),
                    format!("بحد أقصى {MAX_ROWS} سطر في الملف الواحد."),
                );
                problems.insert(0, too_long);
                break;
            }
            if record.len() > expected.len() {
                problems.push(problem(
                    n,
                    "row",
                    // Only what is too much: the whole line would name the person together with the amount.
                    &record.iter().skip(expected.len()).collect::<Vec<_>>().join(","),
                    "More columns than the first line: a decimal comma, or a comma in a text without quotes?",
                    "أعمدة أكثر من السطر الأول: فاصلة عشرية، أو فاصلة في نص بلا علامات تنصيص؟",
                ));
                continue;
            }
            let get = |k: usize| record.get(k).unwrap_or("").to_owned();
            let no = get(0);
            let Some(person) = staff.get(&no) else {
                problems.push(problem(n, "employee_no", &no, "No employee has this number.", "لا يوجد موظف بهذا الرقم."));
                continue;
            };
            if caller.owns(person.id) {
                problems.push(problem(
                    n,
                    "employee_no",
                    &no,
                    "This is your own pay: another HR person has to import it.",
                    "هذا راتبك أنت: يجب أن يستورده موظف آخر في الموارد البشرية.",
                ));
                continue;
            }
            match kind {
                ImportKind::Time => {
                    let (date_s, kind_s, hours_s) = (get(1), get(2), get(3));
                    let date = NaiveDate::parse_from_str(&date_s, "%Y-%m-%d").ok();
                    let tk = parse_kind::<TimeKind>(&kind_s);
                    let hours = amount(&hours_s);
                    let mut ok = true;
                    if date.is_none() {
                        problems.push(problem(n, "date", &date_s, "Write the date as YYYY-MM-DD.", "اكتب التاريخ بالصيغة YYYY-MM-DD."));
                        ok = false;
                    }
                    if tk.is_none() {
                        problems.push(problem(
                            n,
                            "kind",
                            &kind_s,
                            "One of overtime, night_overtime, rest_day, public_holiday, unpaid_absence.",
                            "أحد: overtime أو night_overtime أو rest_day أو public_holiday أو unpaid_absence.",
                        ));
                        ok = false;
                    }
                    match hours {
                        Some(h) if h >= Decimal::ZERO && h <= Decimal::from(16) => {}
                        _ => {
                            problems.push(problem(
                                n,
                                "hours",
                                &hours_s,
                                "Hours between 0 and 16, at most two decimals.",
                                "ساعات بين 0 و16، بحد أقصى منزلتين عشريتين.",
                            ));
                            ok = false;
                        }
                    }
                    let note = get(4);
                    if note.chars().count() > 200 || !one_line(&note) {
                        problems.push(problem(
                            n,
                            "note",
                            &note,
                            "A note of at most 200 characters, on one line.",
                            "ملاحظة بحد أقصى 200 حرف في سطر واحد.",
                        ));
                        ok = false;
                    }
                    let (Some(date), Some(tk), Some(hours), true) = (date, tk, hours, ok) else { continue };
                    if date < person.join_date || person.last_day.is_some_and(|l| date > l) {
                        problems.push(problem(
                            n,
                            "date",
                            &date_s,
                            "The employee is not employed on this day.",
                            "الموظف ليس على رأس عمله في هذا اليوم.",
                        ));
                        continue;
                    }
                    let latest = payroll::latest_time_entry(today);
                    if date > latest {
                        problems.push(problem(
                            n,
                            "date",
                            &date_s,
                            format!("Not later than {latest}, the end of next month."),
                            format!("ليس بعد {latest}، نهاية الشهر القادم."),
                        ));
                        continue;
                    }
                    if tk != TimeKind::UnpaidAbsence && hours.is_zero() {
                        problems.push(problem(n, "hours", &hours_s, "Hours of work cannot be 0.", "لا يمكن أن تكون ساعات العمل 0."));
                        continue;
                    }
                    if let Some(Status::Approved | Status::Paid) = runs.get(&Period::of(date)) {
                        problems.push(problem(
                            n,
                            "date",
                            &date_s,
                            "The payroll of this month is approved. Wait until it is locked.",
                            "رواتب هذا الشهر معتمدة. انتظر حتى تُقفل.",
                        ));
                        continue;
                    }
                    if !seen.insert((person.id, date, kind_s.clone())) {
                        problems.push(problem(
                            n,
                            "date",
                            &date_s,
                            "The same employee, day and kind are in the file twice.",
                            "الموظف واليوم والنوع نفسها مكررة في الملف.",
                        ));
                        continue;
                    }
                    rows.push(Row::Time { line: n, employee: person.id, date, kind_code: kind_s, hours, note });
                }
                ImportKind::Items => {
                    let (period_s, cat_s, label, amount_s, label_ar) = (get(1), get(2), get(3), get(4), get(5));
                    let period = Period::from_str(&period_s).ok();
                    let category = Category::parse(&cat_s);
                    let value = amount(&amount_s);
                    let mut ok = true;
                    if period.is_none() {
                        problems.push(problem(n, "period", &period_s, "Write the month as YYYY-MM.", "اكتب الشهر بالصيغة YYYY-MM."));
                        ok = false;
                    }
                    if category.is_none() {
                        problems.push(problem(
                            n,
                            "category",
                            &cat_s,
                            "Not a category: bonus, commission, allowance, reimbursement, other_earning, fine, damage, other_deduction…",
                            "ليست فئة معروفة.",
                        ));
                        ok = false;
                    }
                    if label.chars().count() < 2 || label.chars().count() > 80 || !one_line(&label) {
                        problems.push(problem(
                            n,
                            "label",
                            &label,
                            "A label of 2 to 80 characters, on one line.",
                            "وصف من 2 إلى 80 حرفًا في سطر واحد.",
                        ));
                        ok = false;
                    }
                    match value {
                        Some(v) if v > Decimal::ZERO && v <= Decimal::from(1_000_000) => {}
                        _ => {
                            problems.push(problem(
                                n,
                                "amount",
                                &amount_s,
                                "An amount above 0 with at most two decimals.",
                                "مبلغ أكبر من صفر بحد أقصى منزلتين عشريتين.",
                            ));
                            ok = false;
                        }
                    }
                    let (Some(period), Some(category), Some(value), true) = (period, category, value, ok) else { continue };
                    if matches!(category, Category::Advance | Category::Loan | Category::Overpayment | Category::CourtDebt) {
                        problems.push(problem(
                            n,
                            "category",
                            &cat_s,
                            "Advances, loans, overpayments and court orders are entered one by one, not imported.",
                            "تُدخل السلف والقروض والمبالغ المدفوعة زيادة وديون المحاكم كلًا على حدة.",
                        ));
                        continue;
                    }
                    if open_from.is_some_and(|o| period < o) {
                        problems.push(problem(
                            n,
                            "period",
                            &period_s,
                            "This month is approved or closed. Put the item in the current month.",
                            "هذا الشهر معتمد أو مقفل. أضف البند إلى الشهر الحالي.",
                        ));
                        continue;
                    }
                    if period > Period::of(today).plus(12) {
                        problems.push(problem(n, "period", &period_s, "At most a year ahead.", "بحد أقصى سنة واحدة من الآن."));
                        continue;
                    }
                    if period.start() > person.last_day.unwrap_or(NaiveDate::MAX) || period.end() < person.join_date {
                        problems.push(problem(
                            n,
                            "period",
                            &period_s,
                            "The employee is not employed in this month.",
                            "الموظف ليس على رأس عمله في هذا الشهر.",
                        ));
                        continue;
                    }
                    let label_ar = if label_ar.trim().is_empty() { label.clone() } else { label_ar };
                    if label_ar.chars().count() < 2 || label_ar.chars().count() > 80 || !one_line(&label_ar) {
                        problems.push(problem(
                            n,
                            "label_ar",
                            &label_ar,
                            "An Arabic label of 2 to 80 characters, on one line.",
                            "وصف عربي من 2 إلى 80 حرفًا في سطر واحد.",
                        ));
                        continue;
                    }
                    if !seen_items.insert((person.id, period, cat_s.clone(), label.clone(), value)) {
                        problems.push(problem(n, "label", &label, "The same item is in the file twice.", "البند نفسه مكرر في الملف."));
                        continue;
                    }
                    rows.push(Row::Item { line: n, employee: person.id, period, category, label, label_ar, amount: value });
                }
            }
        }
        if rows.is_empty() && problems.is_empty() {
            problems.push(problem(0, "file", "", "The file has no rows.", "لا يحتوي الملف على أي سطر."));
        }
    }

    // What the database holds already counts as a problem too: an import never overwrites and never posts twice.
    if problems.is_empty() {
        // Employee rows before runs, as everywhere, so that nobody enters time for the same day meanwhile.
        let people: Vec<Uuid> = rows
            .iter()
            .map(|r| match r {
                Row::Time { employee, .. } | Row::Item { employee, .. } => *employee,
            })
            .collect();
        sqlx::query_scalar!("SELECT id FROM employees WHERE id = ANY($1) ORDER BY id FOR UPDATE", &people).fetch_all(&mut *tx).await?;
        // Hours of work by person and day: those of the file on top of those recorded.
        let mut worked: HashMap<(Uuid, NaiveDate), Decimal> = HashMap::new();
        for r in &rows {
            match r {
                Row::Time { line, employee, date, kind_code, hours, .. } => {
                    if kind_code != "unpaid_absence" {
                        let day = match worked.entry((*employee, *date)) {
                            Entry::Occupied(e) => e.into_mut(),
                            Entry::Vacant(e) => e.insert(payroll::hours_on(&mut tx, *employee, *date).await?),
                        };
                        *day += hours;
                        if *day > payroll::HOURS_A_DAY {
                            problems.push(problem(
                                *line,
                                "hours",
                                &hours.to_string(),
                                format!("With this line the day has {day} hours of work."),
                                format!("مع هذا السطر تبلغ ساعات العمل في هذا اليوم {day}."),
                            ));
                        }
                    }
                    let exists = sqlx::query_scalar!(
                        r#"SELECT EXISTS (SELECT 1 FROM time_entries WHERE employee_id = $1 AND work_date = $2 AND kind = $3) AS "e!""#,
                        employee,
                        date,
                        kind_code
                    )
                    .fetch_one(&mut *tx)
                    .await?;
                    if exists {
                        problems.push(problem(*line, "date", &date.to_string(), "This is recorded already.", "هذا مسجل من قبل."));
                    }
                }
                Row::Item { line, employee, period, category, label, amount, .. } => {
                    let exists = sqlx::query_scalar!(
                        r#"SELECT EXISTS (SELECT 1 FROM pay_items WHERE employee_id = $1 AND start_period = $2 AND category = $3
                                             AND label = $4 AND amount = $5 AND NOT recurring) AS "e!""#,
                        employee,
                        period.start(),
                        category.code(),
                        label,
                        amount
                    )
                    .fetch_one(&mut *tx)
                    .await?;
                    if exists {
                        problems.push(problem(
                            *line,
                            "label",
                            label,
                            "This item is in this month already.",
                            "هذا البند موجود في هذا الشهر من قبل.",
                        ));
                    }
                }
            }
        }
    }

    // Runs are locked in the order of their months (`runs::lock_from`), so the rows are applied in that order too.
    rows.sort_by_key(|r| match r {
        Row::Time { date, .. } => *date,
        Row::Item { period, .. } => period.start(),
    });
    let total = rows.len();
    if !problems.is_empty() {
        return reject(tx, id, total, problems).await;
    }

    for r in &rows {
        match r {
            Row::Time { employee, date, kind_code, hours, note, .. } => {
                runs::touch(&mut tx, &caller, *employee, *date, *date, "Imported time").await?;
                sqlx::query!(
                    "INSERT INTO time_entries (id, employee_id, work_date, kind, hours, note, import_id) VALUES ($1, $2, $3, $4, $5, $6, $7)",
                    Uuid::now_v7(),
                    employee,
                    date,
                    kind_code,
                    hours,
                    note,
                    id
                )
                .execute(&mut *tx)
                .await?;
            }
            Row::Item { employee, period, category, label, label_ar, amount, .. } => {
                runs::touch(&mut tx, &caller, *employee, period.start(), period.end(), "Imported item").await?;
                sqlx::query!(
                    "INSERT INTO pay_items (id, employee_id, category, label, label_ar, amount, start_period, recurring, import_id, created_by)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, false, $8, $9)",
                    Uuid::now_v7(),
                    employee,
                    category.code(),
                    label,
                    label_ar,
                    amount,
                    period.start(),
                    id,
                    caller.id
                )
                .execute(&mut *tx)
                .await?;
            }
        }
    }
    sqlx::query!("UPDATE imports SET status = 'applied', rows = $2, problems = '[]', finished_at = now() WHERE id = $1", id, total as i32)
        .execute(&mut *tx)
        .await?;
    audit::record(&mut *tx, &caller, "import.apply", "import", &id.to_string(), None, json!({ "rows": total })).await?;
    tx.commit().await?;
    Ok(Applied { status: "applied".into(), rows: total, problems: 0 })
}

/// Nothing of the file is posted; its problems are kept for the person who sent it.
async fn reject(mut tx: Transaction<'_, Postgres>, id: Uuid, rows: usize, mut problems: Vec<RowProblem>) -> Result<Applied> {
    let found = problems.len();
    if found > MAX_PROBLEMS {
        problems.truncate(MAX_PROBLEMS);
        let more = found - MAX_PROBLEMS;
        problems.push(problem(0, "file", "", format!("And {more} more problems."), format!("ومشكلات أخرى عددها {more}.")));
    }
    sqlx::query!(
        "UPDATE imports SET status = 'rejected', rows = $2, problems = $3, finished_at = now() WHERE id = $1",
        id,
        rows as i32,
        json!(problems)
    )
    .execute(&mut *tx)
    .await?;
    audit::system(&mut *tx, "import.reject", "import", &id.to_string(), None, json!({ "problems": found })).await?;
    tx.commit().await?;
    Ok(Applied { status: "rejected".into(), rows, problems: found })
}

/// The job of a file has failed for good. The file was not posted, and it can be sent again: only files that wait or
/// were posted count as sent.
pub async fn gave_up(db: &mut PgConnection, id: Uuid) -> Result<()> {
    let why = problem(
        0,
        "file",
        "",
        "Something went wrong on our side and nothing was posted. Send the file again.",
        "حدث خطأ من جانبنا ولم يُسجَّل شيء. أرسل الملف من جديد.",
    );
    let failed = sqlx::query!(
        "UPDATE imports SET status = 'failed', problems = $2, finished_at = now() WHERE id = $1 AND status = 'queued'",
        id,
        json!([why])
    )
    .execute(&mut *db)
    .await?
    .rows_affected();
    if failed == 1 {
        audit::system(&mut *db, "import.fail", "import", &id.to_string(), None, json!({})).await?;
    }
    Ok(())
}

#[derive(Serialize, ToSchema)]
pub struct ImportView {
    pub id: Uuid,
    pub kind: String,
    pub file_name: String,
    /// queued, applied, rejected (see `problems`) or failed (nothing was posted, send the file again).
    pub status: String,
    pub rows: i32,
    /// The first 500; a last one with row 0 says how many more there are.
    pub problems: Vec<RowProblem>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub finished_at: Option<chrono::DateTime<chrono::Utc>>,
}

pub async fn list(db: &PgPool) -> Result<Vec<ImportView>> {
    Ok(sqlx::query!(
        "SELECT id, kind, file_name, status, rows, problems, created_at, finished_at FROM imports ORDER BY created_at DESC LIMIT 50"
    )
    .fetch_all(db)
    .await?
    .into_iter()
    .map(|i| ImportView {
        id: i.id,
        kind: i.kind,
        file_name: i.file_name,
        status: i.status,
        rows: i.rows,
        problems: serde_json::from_value(i.problems).unwrap_or_default(),
        created_at: i.created_at,
        finished_at: i.finished_at,
    })
    .collect())
}
