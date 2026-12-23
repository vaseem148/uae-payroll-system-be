//! From the database to the engine: everything that one month's payslips depend on, read in a few queries.
//!
//! The engine itself (`ratib_engine::payslip::calculate`) is pure. This module decides what it is given: contract
//! versions as they are now (so a back-dated raise shows up), approved leave, time entries, one-off and recurring
//! items, what is left of each advance, and for months that are locked already, the corrections to settle.

use crate::error::{AppError, Result};
use chrono::NaiveDate;
use ratib_engine::{
    Period, RuleSet, Text,
    leave::{self, LeaveKind},
    payslip::{
        self, Advance, Category, Contract, Exit, Holiday, Item, LeaveSpan, PayInput, Payslip, Previous, PreviousLine, Retro, Section,
        TimeEntry, TimeKind,
    },
    rules,
};
use rust_decimal::Decimal;
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use std::collections::{BTreeMap, HashMap};
use uuid::Uuid;

/// Lines that a correction of a locked month recalculates: pay from the contract, time, days without pay, and the final
/// settlement. Deductions (advances, pension) are not recalculated afterwards; see the README.
pub const RETRO_CODES: [&str; 16] = [
    "basic",
    "housing",
    "transport",
    "other_allowance",
    "overtime",
    "overtime_night",
    "rest_day_work",
    "public_holiday_work",
    "unpaid_absence",
    "unpaid_leave",
    "sick_half_pay",
    "sick_unpaid",
    "maternity_half_pay",
    "maternity_unpaid",
    "gratuity",
    "leave_encashment",
];

/// The hours of all kinds of work that one day has room for.
pub const HOURS_A_DAY: Decimal = Decimal::from_parts(24, 0, 0, false, 0);

/// Time is entered for days gone by and, for absences known ahead, up to the end of next month. A later day is a
/// slip of the finger ("2062"), and no run would ever pay it.
pub fn latest_time_entry(today: NaiveDate) -> NaiveDate {
    Period::of(today).next().end()
}

/// The hours of work recorded for a day so far.
pub async fn hours_on(db: &mut PgConnection, employee: Uuid, day: NaiveDate) -> Result<Decimal> {
    Ok(sqlx::query_scalar!(
        r#"SELECT coalesce(sum(hours), 0) AS "h!" FROM time_entries WHERE employee_id = $1 AND work_date = $2 AND kind <> 'unpaid_absence'"#,
        employee,
        day
    )
    .fetch_one(&mut *db)
    .await?)
}

pub fn first_day(period: Period) -> NaiveDate {
    period.start()
}

/// The name of the company, which every page shows. A server without the demo has none until its data is set up.
pub async fn company_name(db: &sqlx::PgPool) -> Result<Text> {
    sqlx::query!("SELECT name, name_ar FROM company WHERE id = 1")
        .fetch_optional(db)
        .await?
        .map(|c| Text::new(c.name, c.name_ar))
        .ok_or_else(|| AppError::conflict("no_company", "This server has no company yet. Run `ratib-api company <file.json>` on it first."))
}

pub async fn rule_sets(db: &mut PgConnection) -> Result<Vec<RuleSet>> {
    let docs = sqlx::query_scalar!("SELECT document FROM rule_sets ORDER BY effective_from").fetch_all(&mut *db).await?;
    docs.into_iter().map(|d| serde_json::from_value::<RuleSet>(d).map_err(|e| AppError::Internal(e.into()))).collect()
}

/// Adds the rule sets that ship with Ratib (`rules::defaults`) that are not in the database yet. A set that is there
/// stays as it is: rule sets are versions and never edited. Returns how many were added.
pub async fn install_rule_sets(db: &mut PgConnection) -> Result<u64> {
    let mut added = 0;
    for set in rules::defaults::all() {
        let document = serde_json::to_value(&set).map_err(|e| AppError::Internal(e.into()))?;
        added += sqlx::query!(
            "INSERT INTO rule_sets (id, effective_from, document) VALUES ($1, $2, $3) ON CONFLICT (id) DO NOTHING",
            set.id,
            set.effective_from,
            document
        )
        .execute(&mut *db)
        .await?
        .rows_affected();
    }
    Ok(added)
}

pub fn in_force(sets: &[RuleSet], period: Period) -> Result<&RuleSet> {
    rules::in_force(sets, period)
        .ok_or_else(|| AppError::conflict("no_rules", format!("No rule set is in force for {}. Add one first.", period.label().en)))
}

pub fn parse_kind<T: serde::de::DeserializeOwned>(code: &str) -> Option<T> {
    serde_json::from_value(serde_json::Value::String(code.to_owned())).ok()
}

/// One employee as the payroll sees them.
#[derive(Clone, Debug)]
pub struct Person {
    pub id: Uuid,
    pub employee_no: String,
    pub name: String,
    pub name_ar: String,
    pub branch_id: Uuid,
    pub department_id: Uuid,
    pub join_date: NaiveDate,
    pub last_day: Option<NaiveDate>,
}

pub struct Loaded {
    pub person: Person,
    pub input: PayInput,
    /// Bank details as WPS needs them; None when the employee has no account on file.
    pub bank: Option<(String, String)>,
}

#[derive(Clone, Copy)]
struct Extras {
    /// Items, advances and last month: what a fresh run needs, and a recalculation of a locked month not. Also the
    /// people who left before the month and still have a correction open.
    full: bool,
    /// "What if they leave on this day?": taken as the last day.
    leaving: Option<NaiveDate>,
}

/// The inputs of every employee employed in `period` (or of `only`), with corrections of locked months. Whoever left
/// before the period is among them only when a correction still pays them something.
pub async fn load(db: &mut PgConnection, sets: &[RuleSet], period: Period, only: Option<Uuid>) -> Result<Vec<Loaded>> {
    let rules = in_force(sets, period)?;
    let loaded = base(db, rules, period, only, Extras { full: true, leaving: None }).await?;
    with_corrections(db, sets, period, loaded).await
}

/// The inputs of the month in which `employee` would leave on `last_day`. None when they are not employed then.
pub async fn load_leaving(db: &mut PgConnection, sets: &[RuleSet], employee: Uuid, last_day: NaiveDate) -> Result<Option<Loaded>> {
    let period = Period::of(last_day);
    let extras = Extras { full: true, leaving: Some(last_day) };
    let loaded = base(db, in_force(sets, period)?, period, Some(employee), extras).await?;
    Ok(with_corrections(db, sets, period, loaded).await?.pop())
}

async fn with_corrections(db: &mut PgConnection, sets: &[RuleSet], period: Period, mut loaded: Vec<Loaded>) -> Result<Vec<Loaded>> {
    let ids: Vec<Uuid> = loaded.iter().map(|l| l.person.id).collect();
    let corrections = sqlx::query!(
        "SELECT employee_id, period FROM corrections
          WHERE settled_run_id IS NULL AND closed_at IS NULL AND period < $1 AND employee_id = ANY($2) ORDER BY employee_id, period",
        first_day(period),
        &ids
    )
    .fetch_all(&mut *db)
    .await?;
    for c in corrections {
        let old = Period::of(c.period);
        let retro = retro_for(db, sets, period, old, c.employee_id).await?;
        if let Some(l) = loaded.iter_mut().find(|l| l.person.id == c.employee_id) {
            l.input.retro.extend(retro);
        }
    }
    loaded.retain(|l| l.person.last_day.is_none_or(|last| last >= period.start()) || pays(&l.input.retro));
    Ok(loaded)
}

fn pays(retro: &[Retro]) -> bool {
    retro.iter().any(|r| r.recalculated > r.paid)
}

/// Whether the run of `period` would pay `employee`, who has left, anything for the locked month `old`.
pub async fn correction_pays(db: &mut PgConnection, sets: &[RuleSet], period: Period, old: Period, employee: Uuid) -> Result<bool> {
    Ok(pays(&retro_for(db, sets, period, old, employee).await?))
}

/// Differences between what was paid for a locked month and what the month comes to now.
async fn retro_for(db: &mut PgConnection, sets: &[RuleSet], current: Period, old: Period, employee: Uuid) -> Result<Vec<Retro>> {
    let rules = in_force(sets, old)?;
    // Nothing is due for a month that the employment, as it is recorded now, does not reach.
    let now = base(db, rules, old, Some(employee), Extras { full: false, leaving: None }).await?.pop();
    let slip = now.map(|now| payslip::calculate(rules, &now.input));
    let recalculated = slip.as_ref().map(Payslip::by_code).unwrap_or_default();
    let detail = |code: &str| {
        let mut lines = slip.iter().flat_map(|s| &s.lines).filter(|l| l.code == code);
        lines.next().filter(|_| lines.next().is_none()).map(|l| l.explain.clone())
    };
    let paid_doc = sqlx::query_scalar!(
        "SELECT p.document FROM payslips p JOIN payroll_runs r ON r.id = p.run_id
          WHERE p.employee_id = $1 AND r.period = $2 AND r.status = 'locked'",
        employee,
        first_day(old)
    )
    .fetch_optional(&mut *db)
    .await?;
    // No payslip: the employee was entered after that month was locked, and nothing was paid for it.
    let mut paid: BTreeMap<String, Decimal> = BTreeMap::new();
    if let Some(doc) = paid_doc {
        let slip: Payslip = serde_json::from_value(doc).map_err(|e| AppError::Internal(e.into()))?;
        paid = signed_lines(&slip);
    }
    // Corrections of the same month paid by runs after it, but before this one.
    let earlier = sqlx::query!(
        r#"SELECT l.source_id AS "source_id!", l.section, l.amount FROM payslip_lines l
             JOIN payslips p ON p.id = l.payslip_id JOIN payroll_runs r ON r.id = p.run_id
            WHERE p.employee_id = $1 AND r.period > $2 AND r.period < $3 AND l.source_id LIKE $4"#,
        employee,
        first_day(old),
        first_day(current),
        format!("{old}:%")
    )
    .fetch_all(&mut *db)
    .await?;
    for e in earlier {
        let Some((_, code)) = e.source_id.split_once(':') else { continue };
        // Also for a line that the locked payslip did not have, such as overtime that came in late.
        *paid.entry(code.to_owned()).or_default() += if e.section == "deduction" { -e.amount } else { e.amount };
    }
    let mut out = Vec::new();
    for code in RETRO_CODES {
        let paid = paid.get(code).copied().unwrap_or_default();
        let new = recalculated.get(code).map_or(Decimal::ZERO, |line| line.1);
        if paid != new {
            out.push(Retro {
                period: old,
                code: code.into(),
                label: payslip::line_label(code),
                paid,
                recalculated: new,
                detail: detail(code),
            });
        }
    }
    Ok(out)
}

async fn base(db: &mut PgConnection, rules: &RuleSet, period: Period, only: Option<Uuid>, extras: Extras) -> Result<Vec<Loaded>> {
    let (start, end) = (period.start(), period.end());
    let people = sqlx::query!(
        r#"SELECT id, employee_no, name, name_ar, branch_id, department_id, join_date, coalesce($5, last_day) AS "last_day?",
                probation_end, uae_national, pension_scheme
           FROM employees e
          WHERE join_date <= $2 AND ($3::uuid IS NULL OR id = $3)
            AND (last_day IS NULL OR last_day >= $1
                 OR ($4 AND EXISTS (SELECT 1 FROM corrections c WHERE c.employee_id = e.id AND c.period < $1
                                       AND c.settled_run_id IS NULL AND c.closed_at IS NULL)))
          ORDER BY employee_no"#,
        start,
        end,
        only,
        extras.full,
        extras.leaving
    )
    .fetch_all(&mut *db)
    .await?;
    let ids: Vec<Uuid> = people.iter().map(|p| p.id).collect();

    let mut contracts: HashMap<Uuid, Vec<Contract>> = HashMap::new();
    for c in sqlx::query!(
        "SELECT employee_id, effective_from, effective_to, basic, housing, transport, other, rest_days, air_ticket_annual
           FROM contracts WHERE employee_id = ANY($1) AND effective_from <= $2 AND (effective_to IS NULL OR effective_to >= $3)
          ORDER BY employee_id, version",
        &ids,
        end,
        // The gratuity of a leaver needs the version that covers the last day, which is in this month anyway.
        start
    )
    .fetch_all(&mut *db)
    .await?
    {
        contracts.entry(c.employee_id).or_default().push(Contract {
            effective_from: c.effective_from,
            effective_to: c.effective_to,
            basic: c.basic,
            housing: c.housing,
            transport: c.transport,
            other: c.other,
            rest_days: c.rest_days.iter().map(|d| (*d).clamp(0, 6) as u32).collect(),
            air_ticket_annual: c.air_ticket_annual,
        });
    }

    let mut time: HashMap<Uuid, Vec<TimeEntry>> = HashMap::new();
    for t in sqlx::query!(
        "SELECT employee_id, work_date, kind, hours FROM time_entries
          WHERE employee_id = ANY($1) AND work_date BETWEEN $2 AND $3 ORDER BY employee_id, work_date, kind",
        &ids,
        start,
        end
    )
    .fetch_all(&mut *db)
    .await?
    {
        let Some(kind) = parse_kind::<TimeKind>(&t.kind) else { continue };
        time.entry(t.employee_id).or_default().push(TimeEntry { date: t.work_date, kind, hours: t.hours });
    }

    let mut leave: HashMap<Uuid, Vec<LeaveSpan>> = HashMap::new();
    for l in sqlx::query!(
        "SELECT employee_id, kind, start_date, end_date FROM leave_requests
          WHERE employee_id = ANY($1) AND status = 'approved' AND start_date <= $3 AND end_date >= $2
          ORDER BY employee_id, start_date",
        &ids,
        start,
        end
    )
    .fetch_all(&mut *db)
    .await?
    {
        let Some(kind) = LeaveKind::parse(&l.kind) else { continue };
        leave.entry(l.employee_id).or_default().push(LeaveSpan { kind, from: l.start_date, to: l.end_date });
    }

    // Sick days of the year of service before this month, and maternity days of the same birth (the 6 months before).
    let sick_since: Vec<NaiveDate> =
        people.iter().map(|p| leave::sick_days_count_from(rules, p.join_date, p.probation_end, start)).collect();
    let before_birth = vec![start - chrono::Days::new(180); ids.len()];
    let sick_before = days_before(db, LeaveKind::Sick, &ids, &sick_since, start).await?;
    let maternity_before = days_before(db, LeaveKind::Maternity, &ids, &before_birth, start).await?;

    // The contract salary of January, or of the day of joining, for pension schemes that set it once a year.
    let january = NaiveDate::from_ymd_opt(period.year, 1, 1).unwrap_or(start);
    let pension_salaries: HashMap<Uuid, Decimal> = sqlx::query!(
        r#"SELECT DISTINCT ON (c.employee_id) c.employee_id, c.basic + c.housing + c.transport + c.other AS "gross!"
             FROM contracts c JOIN employees e ON e.id = c.employee_id
            WHERE c.employee_id = ANY($1) AND e.pension_scheme IS NOT NULL AND c.effective_from <= greatest(e.join_date, $2)
            ORDER BY c.employee_id, c.effective_from DESC"#,
        &ids,
        january
    )
    .fetch_all(&mut *db)
    .await?
    .into_iter()
    .map(|c| (c.employee_id, c.gross))
    .collect();

    let holidays: Vec<Holiday> =
        sqlx::query!("SELECT day, name, name_ar FROM holidays WHERE day BETWEEN $1 AND $2 ORDER BY day", start, end)
            .fetch_all(&mut *db)
            .await?
            .into_iter()
            .map(|h| Holiday { date: h.day, name: Text::new(h.name, h.name_ar) })
            .collect();

    let mut items: HashMap<Uuid, Vec<Item>> = HashMap::new();
    let mut advances: HashMap<Uuid, Vec<Advance>> = HashMap::new();
    let mut previous: HashMap<Uuid, Previous> = HashMap::new();
    if extras.full {
        // What falls due this month, and what a cap held back the last time the item was on a payslip.
        for i in sqlx::query!(
            r#"SELECT i.id, i.employee_id, i.category, i.label, i.label_ar, i.recurring,
                      CASE WHEN (e.last_day IS NULL OR e.last_day >= $2)
                                AND (CASE WHEN i.recurring THEN i.end_period IS NULL OR i.end_period >= $2 ELSE i.start_period = $2 END)
                           THEN i.amount ELSE 0 END AS "due!",
                      coalesce(h.carried, 0) AS "held_back!"
                 FROM pay_items i JOIN employees e ON e.id = i.employee_id
                 LEFT JOIN LATERAL (SELECT l.carried FROM payslip_lines l
                                      JOIN payslips p ON p.id = l.payslip_id JOIN payroll_runs r ON r.id = p.run_id
                                     WHERE l.source_id = i.id::text AND r.period < $2 ORDER BY r.period DESC LIMIT 1) h ON true
                WHERE i.employee_id = ANY($1) AND i.start_period <= $2
                ORDER BY i.employee_id, i.created_at, i.id"#,
            &ids,
            start
        )
        .fetch_all(&mut *db)
        .await?
        {
            let Some(category) = Category::parse(&i.category) else { continue };
            if i.due.is_zero() && i.held_back.is_zero() {
                continue;
            }
            items.entry(i.employee_id).or_default().push(Item {
                id: i.id.to_string(),
                category,
                label: Text::new(i.label, i.label_ar),
                amount: i.due,
                recurring: i.recurring,
                held_back: i.held_back,
            });
        }

        // A leaver pays back every advance now, also one whose instalments were to start later.
        for a in sqlx::query!(
            r#"SELECT a.id, a.employee_id, a.granted_on, a.instalment,
                      a.principal - coalesce((SELECT sum(l.amount) FROM payslip_lines l
                          JOIN payslips p ON p.id = l.payslip_id JOIN payroll_runs r ON r.id = p.run_id
                         WHERE l.source_id = a.id::text AND r.period < $2), 0) AS "outstanding!"
                 FROM advances a JOIN employees e ON e.id = a.employee_id
                WHERE a.employee_id = ANY($1) AND (a.first_period <= $2 OR coalesce($4, e.last_day) <= $3)
                ORDER BY a.employee_id, a.granted_on, a.id"#,
            &ids,
            start,
            end,
            extras.leaving
        )
        .fetch_all(&mut *db)
        .await?
        {
            if a.outstanding <= Decimal::ZERO {
                continue;
            }
            let granted = ratib_engine::text::date(a.granted_on);
            advances.entry(a.employee_id).or_default().push(Advance {
                id: a.id.to_string(),
                label: Text::new(format!("Salary advance of {}", granted.en), format!("سلفة راتب بتاريخ {}", granted.ar)),
                outstanding: a.outstanding,
                instalment: a.instalment,
            });
        }

        for p in sqlx::query!(
            "SELECT p.employee_id, p.document FROM payslips p JOIN payroll_runs r ON r.id = p.run_id
              WHERE r.period = $1 AND p.employee_id = ANY($2)",
            first_day(period.prev()),
            &ids
        )
        .fetch_all(&mut *db)
        .await?
        {
            let Ok(slip) = serde_json::from_value::<Payslip>(p.document) else { continue };
            let lines = slip.by_code().into_iter().map(|(code, (label, amount))| PreviousLine { code, label, amount }).collect();
            previous.insert(p.employee_id, Previous { period: period.prev(), net: slip.net, lines });
        }
    }

    let mut exits: HashMap<Uuid, Exit> = HashMap::new();
    let leavers: Vec<(Uuid, NaiveDate, NaiveDate)> =
        people.iter().filter_map(|p| p.last_day.filter(|d| period.contains(*d)).map(|d| (p.id, p.join_date, d))).collect();
    for (id, join, last) in leavers {
        let served = service_days(db, rules, &[id], last).await?.remove(&id).unwrap_or_default();
        let accrued = leave::annual_accrued(rules, join, last, served.unpaid).days;
        exits.insert(id, Exit { leave_balance_days: accrued - served.annual_taken, service_unpaid_days: served.unpaid });
    }

    let banks: HashMap<Uuid, (String, String)> =
        sqlx::query!("SELECT employee_id, iban, routing_code FROM bank_accounts WHERE employee_id = ANY($1)", &ids)
            .fetch_all(&mut *db)
            .await?
            .into_iter()
            .map(|b| (b.employee_id, (b.iban, b.routing_code)))
            .collect();

    Ok(people
        .into_iter()
        .map(|p| {
            let input = PayInput {
                period,
                join_date: p.join_date,
                last_day: p.last_day,
                probation_end: p.probation_end,
                uae_national: p.uae_national,
                pension_scheme: p.pension_scheme.clone(),
                pension_salary: pension_salaries.get(&p.id).copied(),
                contracts: contracts.remove(&p.id).unwrap_or_default(),
                time: time.remove(&p.id).unwrap_or_default(),
                leave: leave.remove(&p.id).unwrap_or_default(),
                sick_days_before: sick_before.get(&p.id).copied().unwrap_or(0),
                maternity_days_before: maternity_before.get(&p.id).copied().unwrap_or(0),
                holidays: holidays.clone(),
                items: items.remove(&p.id).unwrap_or_default(),
                advances: advances.remove(&p.id).unwrap_or_default(),
                retro: Vec::new(),
                exit: exits.remove(&p.id),
                previous: previous.remove(&p.id),
            };
            Loaded {
                bank: banks.get(&p.id).cloned(),
                person: Person {
                    id: p.id,
                    employee_no: p.employee_no,
                    name: p.name,
                    name_ar: p.name_ar,
                    branch_id: p.branch_id,
                    department_id: p.department_id,
                    join_date: p.join_date,
                    last_day: p.last_day,
                },
                input,
            }
        })
        .collect())
}

/// Approved leave days of one kind before `start`, for each employee from their own day in `since` on.
async fn days_before(
    db: &mut PgConnection,
    kind: LeaveKind,
    employees: &[Uuid],
    since: &[NaiveDate],
    start: NaiveDate,
) -> Result<HashMap<Uuid, u32>> {
    let rows = sqlx::query!(
        r#"SELECT l.employee_id, sum(greatest(least(l.end_date, $3::date - 1) - greatest(l.start_date, w.since) + 1, 0))::int AS "days!"
             FROM unnest($1::uuid[], $2::date[]) AS w (employee_id, since)
             JOIN leave_requests l ON l.employee_id = w.employee_id AND l.kind = $4 AND l.status = 'approved'
                                  AND l.start_date < $3 AND l.end_date >= w.since
            GROUP BY l.employee_id"#,
        employees,
        since,
        start,
        kind.code()
    )
    .fetch_all(&mut *db)
    .await?;
    Ok(rows.into_iter().map(|r| (r.employee_id, r.days.max(0) as u32)).collect())
}

/// What the whole service of an employee adds up to by a day, for the gratuity and the leave balance.
#[derive(Clone, Copy, Debug, Default)]
pub struct ServiceDays {
    /// Days that do not count as service: unpaid leave (Art. 33(2)), absence without pay (Art. 51(4)) and maternity leave
    /// beyond the paid days (Art. 30).
    pub unpaid: u32,
    /// Annual leave days taken; of a leave that goes on after the day, only the days up to it.
    pub annual_taken: Decimal,
}

/// [`ServiceDays`] of each employee up to and including `until`.
pub async fn service_days(
    db: &mut PgConnection,
    rules: &RuleSet,
    employees: &[Uuid],
    until: NaiveDate,
) -> Result<HashMap<Uuid, ServiceDays>> {
    let mut all: HashMap<Uuid, ServiceDays> = employees.iter().map(|id| (*id, ServiceDays::default())).collect();
    // A day of absence that falls on approved leave is a day of leave, here as on the payslip.
    for r in sqlx::query!(
        r#"SELECT employee_id AS "employee_id!", count(*)::int AS "days!" FROM (
               SELECT l.employee_id, d::date AS day FROM leave_requests l, generate_series(l.start_date, least(l.end_date, $2), interval '1 day') d
                WHERE l.employee_id = ANY($1) AND l.kind = 'unpaid' AND l.status = 'approved' AND l.start_date <= $2
               UNION
               SELECT t.employee_id, t.work_date FROM time_entries t
                WHERE t.employee_id = ANY($1) AND t.kind = 'unpaid_absence' AND t.work_date <= $2
                  AND NOT EXISTS (SELECT 1 FROM leave_requests l WHERE l.employee_id = t.employee_id AND l.status = 'approved'
                                     AND t.work_date BETWEEN l.start_date AND l.end_date)) x
            GROUP BY employee_id"#,
        employees,
        until
    )
    .fetch_all(&mut *db)
    .await?
    {
        all.entry(r.employee_id).or_default().unpaid += r.days.max(0) as u32;
    }
    // The maternity days of one birth lie within half a year; those after the paid 60 are not service.
    let paid = i64::from(rules.maternity.full_pay_days.value + rules.maternity.half_pay_days.value);
    for r in sqlx::query!(
        r#"WITH days AS (SELECT l.employee_id, d::date AS day
                           FROM leave_requests l, generate_series(l.start_date, least(l.end_date, $2), interval '1 day') d
                          WHERE l.employee_id = ANY($1) AND l.kind = 'maternity' AND l.status = 'approved' AND l.start_date <= $2)
           SELECT employee_id AS "employee_id!", count(*)::int AS "days!"
             FROM (SELECT employee_id, count(*) OVER (PARTITION BY employee_id ORDER BY day
                              RANGE BETWEEN interval '180 days' PRECEDING AND CURRENT ROW) AS nth FROM days) x
            WHERE nth > $3 GROUP BY employee_id"#,
        employees,
        until,
        paid
    )
    .fetch_all(&mut *db)
    .await?
    {
        all.entry(r.employee_id).or_default().unpaid += r.days.max(0) as u32;
    }
    for r in sqlx::query!(
        "SELECT employee_id, start_date, end_date, days FROM leave_requests
          WHERE employee_id = ANY($1) AND kind = 'annual' AND status = 'approved' AND start_date <= $2",
        employees,
        until
    )
    .fetch_all(&mut *db)
    .await?
    {
        let days = if r.end_date <= until {
            r.days
        } else {
            crate::leave::days_of(db, rules, r.employee_id, LeaveKind::Annual, r.start_date, until).await?
        };
        all.entry(r.employee_id).or_default().annual_taken += Decimal::from(days);
    }
    Ok(all)
}

/// A stable hash of everything a payslip depends on. The same inputs give the same payslip, so a recalculation
/// with an unchanged hash writes nothing.
pub fn input_hash(rules: &RuleSet, input: &PayInput) -> String {
    let mut h = Sha256::new();
    h.update(rules.id.as_bytes());
    h.update(serde_json::to_vec(input).unwrap_or_default());
    hex::encode(h.finalize())
}

/// Lines with the sign they have in net pay, for comparisons.
pub fn signed_lines(slip: &Payslip) -> BTreeMap<String, Decimal> {
    slip.lines.iter().filter(|l| l.section != Section::Employer).fold(BTreeMap::new(), |mut all, l| {
        *all.entry(l.code.clone()).or_insert(Decimal::ZERO) += if l.section == Section::Deduction { -l.amount } else { l.amount };
        all
    })
}
