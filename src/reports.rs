//! Reports: the payroll register, cost by department or branch, the monthly provisions for gratuity and leave,
//! the journal for the ledger. (WPS compliance is in `wps`.)

use crate::{
    error::{AppError, Result},
    payroll::{self, ServiceDays, first_day},
};
use chrono::NaiveDate;
use ratib_engine::{
    Period, Text,
    gratuity::{self, GratuityInput},
    leave,
    money::fils,
};
use rust_decimal::Decimal;
use serde::Serialize;
use sqlx::PgPool;
use std::collections::{BTreeMap, HashMap};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema, Clone)]
pub struct RegisterRow {
    pub payslip_id: Uuid,
    pub employee_id: Uuid,
    pub employee_no: String,
    pub name: Text,
    pub department: Text,
    pub branch: Text,
    pub days_paid: i32,
    #[schema(value_type = String)]
    pub basic: Decimal,
    #[schema(value_type = String)]
    pub allowances: Decimal,
    #[schema(value_type = String)]
    pub overtime: Decimal,
    /// Everything else earned: items, corrections, final settlement, less days without pay.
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
}

#[derive(Serialize, ToSchema)]
pub struct Register {
    pub period: Period,
    pub status: String,
    pub rows: Vec<RegisterRow>,
    pub totals: RegisterRow,
}

/// What gross pay consists of. The register, the lists of payslips and the totals of a run all divide it here.
#[derive(Clone, Copy, Debug, Default)]
pub struct Parts {
    pub basic: Decimal,
    pub housing: Decimal,
    pub transport: Decimal,
    pub other_allowance: Decimal,
    /// Extra hours, night hours, work on rest days and public holidays.
    pub overtime: Decimal,
    /// Everything else earned: items, corrections, final settlement, less days without pay. Below zero when the days
    /// without pay are more than the rest.
    pub other: Decimal,
}

impl Parts {
    fn add(&mut self, code: &str, amount: Decimal) {
        *match code {
            "basic" => &mut self.basic,
            "housing" => &mut self.housing,
            "transport" => &mut self.transport,
            "other_allowance" => &mut self.other_allowance,
            "overtime" | "overtime_night" | "rest_day_work" | "public_holiday_work" => &mut self.overtime,
            _ => &mut self.other,
        } += amount;
    }

    pub fn allowances(&self) -> Decimal {
        self.housing + self.transport + self.other_allowance
    }
}

/// The parts of each of these payslips.
pub async fn parts_of_payslips(db: &PgPool, payslips: &[Uuid]) -> Result<HashMap<Uuid, Parts>> {
    let mut all: HashMap<Uuid, Parts> = HashMap::new();
    for l in sqlx::query!("SELECT payslip_id, code, amount FROM payslip_lines WHERE payslip_id = ANY($1) AND section = 'earning'", payslips)
        .fetch_all(db)
        .await?
    {
        all.entry(l.payslip_id).or_default().add(&l.code, l.amount);
    }
    Ok(all)
}

/// The parts of the total of each of these runs.
pub async fn parts_of_runs(db: &PgPool, runs: &[Uuid]) -> Result<HashMap<Uuid, Parts>> {
    let mut all: HashMap<Uuid, Parts> = HashMap::new();
    for l in sqlx::query!(
        r#"SELECT p.run_id, l.code, sum(l.amount) AS "amount!" FROM payslip_lines l JOIN payslips p ON p.id = l.payslip_id
            WHERE p.run_id = ANY($1) AND l.section = 'earning' GROUP BY p.run_id, l.code"#,
        runs
    )
    .fetch_all(db)
    .await?
    {
        all.entry(l.run_id).or_default().add(&l.code, l.amount);
    }
    Ok(all)
}

pub async fn register(db: &PgPool, period: Period) -> Result<Register> {
    let run = sqlx::query!("SELECT id, status FROM payroll_runs WHERE period = $1", first_day(period))
        .fetch_optional(db)
        .await?
        .ok_or_else(|| AppError::conflict("no_run", format!("There is no run for {}.", period.label().en)))?;
    let rows = sqlx::query!(
        r#"SELECT p.id, p.employee_id, e.employee_no, e.name, e.name_ar, d.name AS dept, d.name_ar AS dept_ar, b.name AS branch, b.name_ar AS branch_ar,
                  p.days_employed - p.days_unpaid AS "days!", p.gross, p.deductions, p.net, p.employer_cost
             FROM payslips p JOIN employees e ON e.id = p.employee_id JOIN departments d ON d.id = e.department_id JOIN branches b ON b.id = e.branch_id
            WHERE p.run_id = $1 ORDER BY e.employee_no"#,
        run.id
    )
    .fetch_all(db)
    .await?;
    let parts = parts_of_payslips(db, &rows.iter().map(|r| r.id).collect::<Vec<_>>()).await?;
    let zero = Decimal::ZERO;
    let mut totals = RegisterRow {
        payslip_id: Uuid::nil(),
        employee_id: Uuid::nil(),
        employee_no: String::new(),
        name: Text::new("Total", "الإجمالي"),
        department: Text::default(),
        branch: Text::default(),
        days_paid: 0,
        basic: zero,
        allowances: zero,
        overtime: zero,
        other: zero,
        gross: zero,
        deductions: zero,
        net: zero,
        employer_cost: zero,
    };
    let rows: Vec<RegisterRow> = rows
        .into_iter()
        .map(|r| {
            let parts = parts.get(&r.id).copied().unwrap_or_default();
            let row = RegisterRow {
                payslip_id: r.id,
                employee_id: r.employee_id,
                employee_no: r.employee_no,
                name: Text::new(r.name, r.name_ar),
                department: Text::new(r.dept, r.dept_ar),
                branch: Text::new(r.branch, r.branch_ar),
                days_paid: r.days,
                basic: parts.basic,
                allowances: parts.allowances(),
                overtime: parts.overtime,
                other: parts.other,
                gross: r.gross,
                deductions: r.deductions,
                net: r.net,
                employer_cost: r.employer_cost,
            };
            totals.basic += row.basic;
            totals.allowances += row.allowances;
            totals.overtime += row.overtime;
            totals.other += row.other;
            totals.gross += row.gross;
            totals.deductions += row.deductions;
            totals.net += row.net;
            totals.employer_cost += row.employer_cost;
            totals.days_paid += row.days_paid;
            row
        })
        .collect();
    Ok(Register { period, status: run.status, rows, totals })
}

/// One CSV cell. A cell that starts like a formula (= + - @, or a tab or carriage return before one) gets a leading
/// apostrophe, so that a spreadsheet shows it instead of running it; negative amounts stay numbers.
pub fn csv_cell(s: &str) -> String {
    let s = if s.starts_with(['=', '+', '-', '@', '\t', '\r']) && s.parse::<Decimal>().is_err() { format!("'{s}") } else { s.to_owned() };
    if s.contains([',', '"', '\n', '\r']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s }
}

pub fn register_csv(r: &Register) -> String {
    let mut out =
        String::from("employee_no,name,department,branch,days_paid,basic,allowances,overtime,other,gross,deductions,net,employer_cost\n");
    for row in r.rows.iter().chain(std::iter::once(&r.totals)) {
        out.push_str(
            &[
                csv_cell(&row.employee_no),
                csv_cell(&row.name.en),
                csv_cell(&row.department.en),
                csv_cell(&row.branch.en),
                row.days_paid.to_string(),
                row.basic.to_string(),
                row.allowances.to_string(),
                row.overtime.to_string(),
                row.other.to_string(),
                row.gross.to_string(),
                row.deductions.to_string(),
                row.net.to_string(),
                row.employer_cost.to_string(),
            ]
            .join(","),
        );
        out.push('\n');
    }
    out
}

#[derive(Serialize, ToSchema)]
pub struct CostRow {
    pub period: Period,
    pub key: String,
    pub name: Text,
    pub cost_centre: String,
    pub headcount: i64,
    #[schema(value_type = String)]
    pub gross: Decimal,
    #[schema(value_type = String)]
    pub employer: Decimal,
    /// Gross plus the company's contributions.
    #[schema(value_type = String)]
    pub total: Decimal,
}

/// Cost per month and department (or branch). People are counted where they are now.
pub async fn cost(db: &PgPool, from: Period, to: Period, by_branch: bool) -> Result<Vec<CostRow>> {
    let rows = sqlx::query!(
        r#"SELECT r.period,
                  CASE WHEN $3 THEN b.code ELSE d.code END AS "key!",
                  CASE WHEN $3 THEN b.name ELSE d.name END AS "name!",
                  CASE WHEN $3 THEN b.name_ar ELSE d.name_ar END AS "name_ar!",
                  CASE WHEN $3 THEN b.establishment_id ELSE d.cost_centre END AS "centre!",
                  count(*) AS "headcount!", sum(p.gross) AS "gross!", sum(p.employer_cost) AS "employer!"
             FROM payslips p JOIN payroll_runs r ON r.id = p.run_id JOIN employees e ON e.id = p.employee_id
             JOIN departments d ON d.id = e.department_id JOIN branches b ON b.id = e.branch_id
            WHERE r.period BETWEEN $1 AND $2
            GROUP BY 1, 2, 3, 4, 5 ORDER BY 1, 2"#,
        first_day(from),
        first_day(to),
        by_branch
    )
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| CostRow {
            period: Period::of(r.period),
            key: r.key,
            name: Text::new(r.name, r.name_ar),
            cost_centre: r.centre,
            headcount: r.headcount,
            gross: r.gross,
            employer: r.employer,
            total: r.gross + r.employer,
        })
        .collect())
}

#[derive(Serialize, ToSchema)]
pub struct ProvisionRow {
    pub employee_id: Uuid,
    pub employee_no: String,
    pub name: Text,
    pub department: Text,
    #[schema(value_type = String)]
    pub years: Decimal,
    /// The gratuity if the employment ended on `as_of`.
    #[schema(value_type = String)]
    pub gratuity: Decimal,
    /// Annual leave earned and not taken by `as_of`, as the final settlement would count it: leave that starts later is
    /// not taken off yet (the leave balance of a person, `Balance`, takes approved leave off as soon as it is approved).
    #[schema(value_type = String)]
    pub leave_days: Decimal,
    /// `leave_days` at the daily basic wage.
    #[schema(value_type = String)]
    pub leave_value: Decimal,
}

#[derive(Serialize, ToSchema)]
pub struct Provisions {
    pub period: Period,
    pub as_of: NaiveDate,
    pub rule_set: String,
    pub rows: Vec<ProvisionRow>,
    #[schema(value_type = String)]
    pub gratuity: Decimal,
    #[schema(value_type = String)]
    pub leave: Decimal,
    /// Last month's totals. The difference, plus what was paid out in the month, is the provision that finance books;
    /// the journal of the run does not contain it, because a later correction can change these figures.
    #[schema(value_type = String)]
    pub gratuity_before: Decimal,
    #[schema(value_type = String)]
    pub leave_before: Decimal,
}

/// What the company would owe if everybody left at the end of `as_of`: gratuity and unused leave.
async fn liability(db: &PgPool, as_of: NaiveDate) -> Result<(String, Vec<ProvisionRow>)> {
    let mut conn = db.acquire().await?;
    let sets = payroll::rule_sets(&mut conn).await?;
    let rules = payroll::in_force(&sets, Period::of(as_of))?.clone();
    let rows = sqlx::query!(
        r#"SELECT e.id, e.employee_no, e.name, e.name_ar, d.name AS dept, d.name_ar AS dept_ar, e.join_date, e.uae_national,
                  c.basic AS "basic?"
             FROM employees e JOIN departments d ON d.id = e.department_id
             LEFT JOIN LATERAL (SELECT basic FROM contracts k WHERE k.employee_id = e.id AND k.effective_from <= $1
                                 ORDER BY k.effective_from DESC LIMIT 1) c ON true
            WHERE e.join_date <= $1 AND (e.last_day IS NULL OR e.last_day > $1)
            ORDER BY e.employee_no"#,
        as_of
    )
    .fetch_all(&mut *conn)
    .await?;
    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    let served = payroll::service_days(&mut conn, &rules, &ids, as_of).await?;
    let out = rows
        .into_iter()
        .map(|r| {
            let basic = r.basic.unwrap_or_default();
            let ServiceDays { unpaid, annual_taken } = served.get(&r.id).copied().unwrap_or_default();
            let g = gratuity::gratuity(
                &rules,
                &GratuityInput {
                    join_date: r.join_date,
                    last_day: as_of,
                    last_basic: basic,
                    unpaid_days: unpaid,
                    uae_national: r.uae_national,
                },
            );
            let accrued = leave::annual_accrued(&rules, r.join_date, as_of, unpaid).days;
            let days = (accrued - annual_taken).max(Decimal::ZERO);
            let (value, _) = leave::encashment(&rules, days, basic);
            ProvisionRow {
                employee_id: r.id,
                employee_no: r.employee_no,
                name: Text::new(r.name, r.name_ar),
                department: Text::new(r.dept, r.dept_ar),
                years: g.years.round_dp(2),
                gratuity: g.amount,
                leave_days: days,
                leave_value: value,
            }
        })
        .collect();
    Ok((rules.id, out))
}

pub async fn provisions(db: &PgPool, period: Period) -> Result<Provisions> {
    let (rule_set, rows) = liability(db, period.end()).await?;
    let (_, before) = liability(db, period.prev().end()).await?;
    let sum = |rows: &[ProvisionRow], f: fn(&ProvisionRow) -> Decimal| fils(rows.iter().map(f).sum());
    Ok(Provisions {
        period,
        as_of: period.end(),
        rule_set,
        gratuity: sum(&rows, |r| r.gratuity),
        leave: sum(&rows, |r| r.leave_value),
        gratuity_before: sum(&before, |r| r.gratuity),
        leave_before: sum(&before, |r| r.leave_value),
        rows,
    })
}

#[derive(Serialize, ToSchema, Clone)]
pub struct JournalLine {
    pub account: String,
    /// The account's name in both languages ("Salaries payable", "رواتب مستحقة الدفع"). The CSV file has the English one.
    pub account_name: Text,
    pub cost_centre: String,
    #[schema(value_type = String)]
    pub debit: Decimal,
    #[schema(value_type = String)]
    pub credit: Decimal,
    /// "Payroll November 2026", "رواتب نوفمبر 2026". The CSV file has the English one.
    pub memo: Text,
}

#[derive(Serialize, ToSchema)]
pub struct Journal {
    pub period: Period,
    pub date: NaiveDate,
    pub lines: Vec<JournalLine>,
    #[schema(value_type = String)]
    pub debits: Decimal,
    #[schema(value_type = String)]
    pub credits: Decimal,
}

/// The account of a line, and whether it is booked on the expense side (with a cost centre).
fn account(code: &str, section: &str) -> (&'static str, bool) {
    // A correction of a locked month goes where the line of that month went.
    match (section, code.strip_prefix("retro_").unwrap_or(code)) {
        ("earning", "basic" | "housing" | "transport" | "other_allowance") => ("5100", true),
        ("earning", c) if c.starts_with("unpaid_") || c.starts_with("sick_") || c.starts_with("maternity_") => ("5100", true),
        ("earning", "overtime" | "overtime_night" | "rest_day_work" | "public_holiday_work") => ("5110", true),
        ("earning", "bonus" | "commission") => ("5120", true),
        ("earning", "reimbursement") => ("5130", true),
        ("earning", "gratuity") => ("2310", false),
        ("earning", "leave_encashment") => ("2320", false),

        ("earning", _) => ("5140", true),
        ("deduction", "pension_employee") => ("2410", false),
        ("deduction", "advance" | "loan") => ("1310", false),
        ("deduction", "overpayment") => ("1320", false),
        ("deduction", "court_debt") => ("2420", false),
        ("deduction", "fine" | "damage") => ("2440", false),
        ("deduction", _) => ("2490", false),
        ("employer", "pension_employer") => ("5200", true),
        ("employer", "air_ticket_accrual") => ("5300", true),
        _ => ("5900", true),
    }
}

/// The name of an account of the journal, in both languages.
fn account_name(account: &str) -> Text {
    let (en, ar) = match account {
        "1310" => ("Staff advances and loans", "سلف وقروض الموظفين"),
        "1320" => ("Staff receivables", "مستحقات على الموظفين"),
        "2100" => ("Salaries payable", "رواتب مستحقة الدفع"),
        "2310" => ("End-of-service provision", "مخصص مكافأة نهاية الخدمة"),
        "2320" => ("Leave provision", "مخصص الإجازات"),
        "2330" => ("Air passage provision", "مخصص تذاكر السفر"),
        "2410" => ("Pension contributions payable", "اشتراكات التقاعد المستحقة الدفع"),
        "2420" => ("Court orders payable", "مبالغ مستحقة بأحكام قضائية"),
        "2440" => ("Fines and damages withheld", "جزاءات وتعويضات مقتطعة"),
        "2490" => ("Other payroll deductions", "استقطاعات أخرى من الرواتب"),
        "5100" => ("Salaries and allowances", "الرواتب والبدلات"),
        "5110" => ("Overtime", "العمل الإضافي"),
        "5120" => ("Bonuses and commissions", "المكافآت والعمولات"),
        "5130" => ("Reimbursed expenses", "المصروفات المستردة"),
        "5140" => ("Other staff pay", "مدفوعات أخرى للموظفين"),
        "5200" => ("Employer pension contributions", "اشتراكات التقاعد على صاحب العمل"),
        "5300" => ("Air passage", "تذاكر السفر"),
        _ => ("Other payroll costs", "تكاليف أخرى للرواتب"),
    };
    Text::new(en, ar)
}

/// Debits and credits of a run, by account and cost centre. It balances: every line is booked twice.
pub async fn journal(db: &PgPool, period: Period) -> Result<Journal> {
    let run = sqlx::query!("SELECT id, status FROM payroll_runs WHERE period = $1", first_day(period))
        .fetch_optional(db)
        .await?
        .ok_or_else(|| AppError::conflict("no_run", format!("There is no run for {}.", period.label().en)))?;
    if !matches!(run.status.as_str(), "approved" | "paid" | "locked") {
        return Err(AppError::conflict("not_approved", "The journal is made from an approved run."));
    }
    // An overpayment that a correction takes back was booked as a cost in the locked month; its source is that month and
    // the line it corrects. Taking it back is less of the same cost, not money from staff receivables.
    let rows = sqlx::query!(
        r#"SELECT l.code, l.section, d.cost_centre, sum(l.amount) AS "amount!",
                  CASE WHEN l.code = 'overpayment' THEN substring(l.source_id FROM '^\d{4}-\d{2}:(.+)$') END AS corrects
             FROM payslip_lines l JOIN payslips p ON p.id = l.payslip_id JOIN employees e ON e.id = p.employee_id
             JOIN departments d ON d.id = e.department_id
            WHERE p.run_id = $1 AND l.code <> 'pension_government'
            GROUP BY l.code, l.section, d.cost_centre, corrects"#,
        run.id
    )
    .fetch_all(db)
    .await?;
    let mut book: BTreeMap<(String, String, bool), Decimal> = BTreeMap::new();
    let mut post = |account: &str, centre: &str, debit: bool, amount: Decimal| {
        if amount.is_zero() {
            return;
        }
        // A negative debit is a credit.
        let (debit, amount) = if amount < Decimal::ZERO { (!debit, -amount) } else { (debit, amount) };
        *book.entry((account.to_owned(), centre.to_owned(), debit)).or_insert(Decimal::ZERO) += amount;
    };
    let mut net = Decimal::ZERO;
    for r in &rows {
        let (acc, expense) = match &r.corrects {
            Some(line) => account(line, "earning"),
            None => account(&r.code, &r.section),
        };
        let centre = if expense { r.cost_centre.as_str() } else { "" };
        match r.section.as_str() {
            "earning" => {
                post(acc, centre, true, r.amount);
                net += r.amount;
            }
            "deduction" => {
                post(acc, centre, false, r.amount);
                net -= r.amount;
            }
            _ => {
                post(acc, centre, true, r.amount);
                let liability = match r.code.as_str() {
                    "pension_employer" => "2410",
                    "air_ticket_accrual" => "2330",
                    _ => "2490",
                };
                post(liability, "", false, r.amount);
            }
        }
    }
    post("2100", "", false, net);
    let label = period.label();
    let memo = Text::new(format!("Payroll {}", label.en), format!("رواتب {}", label.ar));
    let lines: Vec<JournalLine> = book
        .into_iter()
        .map(|((account, cost_centre, debit), amount)| JournalLine {
            account_name: account_name(&account),
            memo: memo.clone(),
            account,
            cost_centre,
            debit: if debit { amount } else { Decimal::ZERO },
            credit: if debit { Decimal::ZERO } else { amount },
        })
        .collect();
    let debits = lines.iter().map(|l| l.debit).sum();
    let credits = lines.iter().map(|l| l.credit).sum();
    Ok(Journal { period, date: period.end(), lines, debits, credits })
}

pub fn journal_csv(j: &Journal) -> String {
    let mut out = String::from("date,account,account_name,cost_centre,debit,credit,memo\n");
    for l in &j.lines {
        out.push_str(&format!(
            "{},{},{},{},{},{},{}\n",
            j.date,
            l.account,
            csv_cell(&l.account_name.en),
            csv_cell(&l.cost_centre),
            l.debit,
            l.credit,
            csv_cell(&l.memo.en)
        ));
    }
    out
}
