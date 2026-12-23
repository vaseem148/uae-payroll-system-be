//! Payslip PDFs that explain every line, salary certificates and salary transfer letters. Made by a job worker
//! (they take a moment), stored with their SHA-256, downloaded from the portal. English unless Arabic is asked for.

use crate::{
    error::{AppError, Result},
    pdf,
};
use chrono::NaiveDate;
use ratib_engine::{
    Explain, Text,
    money::aed,
    payslip::{Line, Payslip, Section},
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Payslip,
    SalaryCertificate,
    SalaryTransferLetter,
}

impl Kind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Payslip => "payslip",
            Self::SalaryCertificate => "salary_certificate",
            Self::SalaryTransferLetter => "salary_transfer_letter",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum Lang {
    #[default]
    En,
    Ar,
}

impl Lang {
    pub fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Ar => "ar",
        }
    }
}

/// What a document job is asked to make.
#[derive(Clone, Debug, Serialize, Deserialize, ToSchema)]
pub struct Request {
    pub kind: Kind,
    pub employee_id: Uuid,
    /// For a payslip.
    #[serde(default)]
    pub payslip_id: Option<Uuid>,
    #[serde(default)]
    pub lang: Lang,
}

struct Person {
    name: Text,
    employee_no: String,
    job: Text,
    department: Text,
    branch: Text,
    join_date: NaiveDate,
    emirates_id: String,
    female: bool,
    bank: Option<(String, String)>,
}

struct Company {
    name: Text,
    address: Text,
    licence: String,
}

fn pick(ar: bool, en: &str, arabic: &str) -> String {
    if ar { arabic.to_owned() } else { en.to_owned() }
}

fn date(ar: bool, d: NaiveDate) -> String {
    ratib_engine::text::date(d).get(ar).to_owned()
}

/// AE07 0331 •••• •••• 3456: enough to recognise the account, not enough to use it.
pub fn mask_iban(iban: &str) -> String {
    if iban.len() < 16 || !iban.is_ascii() {
        return "••••".to_owned();
    }
    format!("{} {} •••• •••• {}", &iban[..4], &iban[4..8], &iban[iban.len() - 4..])
}

async fn company(db: &mut PgConnection) -> Result<Company> {
    let c = sqlx::query!("SELECT name, name_ar, address, address_ar, trade_licence FROM company WHERE id = 1").fetch_one(&mut *db).await?;
    Ok(Company { name: Text::new(c.name, c.name_ar), address: Text::new(c.address, c.address_ar), licence: c.trade_licence })
}

async fn person(db: &mut PgConnection, id: Uuid) -> Result<Person> {
    let p = sqlx::query!(
        r#"SELECT e.name, e.name_ar, e.employee_no, e.job_title, e.job_title_ar, d.name AS dept, d.name_ar AS dept_ar,
                  b.name AS branch, b.name_ar AS branch_ar, e.join_date, e.emirates_id, e.gender,
                  a.bank_name AS "bank_name?", a.iban AS "iban?"
             FROM employees e JOIN departments d ON d.id = e.department_id JOIN branches b ON b.id = e.branch_id
             LEFT JOIN bank_accounts a ON a.employee_id = e.id WHERE e.id = $1"#,
        id
    )
    .fetch_optional(&mut *db)
    .await?
    .ok_or_else(AppError::not_found)?;
    Ok(Person {
        name: Text::new(p.name, p.name_ar),
        employee_no: p.employee_no,
        job: Text::new(p.job_title, p.job_title_ar),
        department: Text::new(p.dept, p.dept_ar),
        branch: Text::new(p.branch, p.branch_ar),
        join_date: p.join_date,
        emirates_id: p.emirates_id,

        female: p.gender == "female",
        bank: p.bank_name.zip(p.iban),
    })
}

fn company_json(c: &Company, ar: bool) -> Value {
    json!({ "name": c.name.get(ar), "address": c.address.get(ar), "licence": format!("{} {}", pick(ar, "Trade licence", "الرخصة التجارية"), c.licence) })
}

fn first_rule(e: &Explain, ar: bool) -> String {
    e.walk()
        .into_iter()
        .find_map(|n| n.rule.as_ref())
        .map(|r| {
            let source = if ar { &r.source.ar } else { &r.source.en };
            format!("{} — {}", r.label.get(ar), source)
        })
        .unwrap_or_default()
}

fn row(l: &Line, ar: bool) -> Value {
    json!({
        "label": l.label.get(ar),
        "amount": aed(l.amount),
        "formula": l.explain.formula.as_ref().map(|f| f.get(ar).to_owned()).unwrap_or_default(),
        "rule": first_rule(&l.explain, ar),
        "note": l.explain.note.as_ref().map(|n| n.get(ar).to_owned()).unwrap_or_default(),
    })
}

/// What stands under every document of the demo, and only there: a real company's letter must not call it fictional.
async fn demo_notice(db: &mut PgConnection, ar: bool) -> Result<String> {
    let demo = sqlx::query_scalar!(r#"SELECT EXISTS (SELECT 1 FROM demo_state) AS "demo!""#).fetch_one(db).await?;
    Ok(if demo {
        pick(
            ar,
            "Ratib demo: the company and the people are fictional. Not legal advice.",
            "نسخة تجريبية من راتب: الشركة والأشخاص من نسج الخيال. ليست استشارة قانونية.",
        )
    } else {
        String::new()
    })
}

pub async fn payslip_data(db: &mut PgConnection, payslip: Uuid, lang: Lang) -> Result<(Value, Uuid)> {
    let ar = lang == Lang::Ar;
    let row_ = sqlx::query!(
        "SELECT p.employee_id, p.document, r.status, r.period FROM payslips p JOIN payroll_runs r ON r.id = p.run_id WHERE p.id = $1",
        payslip
    )
    .fetch_optional(&mut *db)
    .await?
    .ok_or_else(AppError::not_found)?;
    let slip: Payslip = serde_json::from_value(row_.document).map_err(|e| AppError::Internal(e.into()))?;
    let c = company(db).await?;
    let p = person(db, row_.employee_id).await?;
    let rounding = pick(
        ar,
        "Every amount is rounded once, to the fils, and net pay is exactly the sum of the lines.",
        "يُقرَّب كل مبلغ مرة واحدة إلى أقرب فلس، وصافي الراتب هو مجموع البنود تمامًا.",
    );
    let notice = format!("{rounding} {}", demo_notice(db, ar).await?);
    let section =
        |s: Section| slip.lines.iter().filter(|l| l.section == s && l.code != "pension_government").map(|l| row(l, ar)).collect::<Vec<_>>();
    let employer: Vec<Value> = section(Section::Employer);
    let total_employer: Decimal =
        slip.lines.iter().filter(|l| l.section == Section::Employer && l.code != "pension_government").map(|l| l.amount).sum();
    let carried: Vec<String> = slip
        .lines
        .iter()
        .filter(|l| l.carried > Decimal::ZERO)
        .map(|l| {
            if ar {
                format!("{}: يُرحَّل {} إلى الشهر التالي بسبب الحد الأقصى للاستقطاعات.", l.label.ar, aed(l.carried))
            } else {
                format!("{}: {} carried to next month because of the cap on deductions.", l.label.en, aed(l.carried))
            }
        })
        .collect();
    let status = match row_.status.as_str() {
        "locked" | "paid" => pick(ar, "Paid", "مدفوع"),
        "approved" => pick(ar, "Approved", "معتمد"),
        _ => pick(ar, "Draft — not approved yet", "مسودة — لم تُعتمد بعد"),
    };
    let facts = vec![
        json!({ "label": pick(ar, "Employee", "الموظف"), "value": p.name.get(ar) }),
        json!({ "label": pick(ar, "Employee no.", "الرقم الوظيفي"), "value": p.employee_no }),
        json!({ "label": pick(ar, "Job title", "المسمى الوظيفي"), "value": p.job.get(ar) }),
        json!({ "label": pick(ar, "Department", "القسم"), "value": p.department.get(ar) }),
        json!({ "label": pick(ar, "Branch", "الفرع"), "value": p.branch.get(ar) }),
        json!({ "label": pick(ar, "Joined", "تاريخ الالتحاق"), "value": date(ar, p.join_date) }),
        json!({ "label": pick(ar, "Days paid", "الأيام المدفوعة"), "value": if ar {
            format!("{} من {} (من {} إلى {})", slip.days.employed - slip.days.unpaid.min(slip.days.employed), slip.days.period, date(ar, slip.from), date(ar, slip.to))
        } else {
            format!("{} of {} ({} to {})", slip.days.employed - slip.days.unpaid.min(slip.days.employed), slip.days.period, date(ar, slip.from), date(ar, slip.to))
        } }),
        json!({ "label": pick(ar, "Bank account", "الحساب البنكي"), "value": p.bank.as_ref().map(|(b, i)| format!("{b} · {}", mask_iban(i))).unwrap_or_else(|| pick(ar, "none on file", "غير مسجل")) }),
        json!({ "label": pick(ar, "Status", "الحالة"), "value": status }),
    ];
    let period = ratib_engine::Period::of(row_.period);
    let data = json!({
        "lang": lang.code(),
        "rtl": ar,
        "fonts": pdf::fonts(ar),
        "title": pick(ar, "Payslip", "قسيمة الراتب"),
        "period": period.label().get(ar),
        "company": company_json(&c, ar),
        "facts": facts,
        "labels": {
            "earnings": pick(ar, "Earnings", "المستحقات"),
            "gross": pick(ar, "Gross pay", "إجمالي المستحقات"),
            "deductions": pick(ar, "Deductions", "الاستقطاعات"),
            "total_deductions": pick(ar, "Total deductions", "إجمالي الاستقطاعات"),
            "net": pick(ar, "Net pay", "صافي الراتب"),
            "employer": pick(ar, "Paid by the company on top (not part of net pay)", "تدفعه الشركة إضافةً (ليس من صافي الراتب)"),
            "total_employer": pick(ar, "Total company contributions", "إجمالي مساهمات الشركة"),
            "carried": pick(ar, "Carried to next month", "مُرحَّل إلى الشهر التالي"),
            "wps": pick(ar, "WPS salary file", "ملف نظام حماية الأجور"),
            "rules": pick(ar, "Rule set", "مجموعة القواعد"),
        },
        "earnings": section(Section::Earning),
        "gross": aed(slip.gross),
        "deductions": section(Section::Deduction),
        "total_deductions": aed(slip.deductions),
        "currency": pick(ar, "AED", "درهم"),
        "net": aed(slip.net),
        "net_formula": if ar { format!("{} − {}", aed(slip.gross), aed(slip.deductions)) } else { format!("Gross {} − deductions {}", aed(slip.gross), aed(slip.deductions)) },
        "employer": employer,
        "total_employer": aed(total_employer),
        "carried": carried,
        "wps": if ar { format!("ثابت {} · متغير {} · أيام إجازة بدون أجر {}", aed(slip.fixed), aed(slip.variable), slip.days.unpaid) } else { format!("Fixed {} · variable {} · unpaid leave days {}", aed(slip.fixed), aed(slip.variable), slip.days.unpaid) },
        "rule_set": slip.rule_set,
        "notice": notice.trim_end(),
        "footer": format!("Ratib · {} · {}", pick(ar, "payslip", "قسيمة راتب"), payslip),
    });
    Ok((data, row_.employee_id))
}

/// An identifier inside Arabic text, kept left to right: without the isolate, "784-1993-1230868-9" would be shown with
/// its groups in reverse order, because digits after Arabic letters are Arabic numbers and a hyphen does not join them.
fn ltr(s: &str) -> String {
    format!("\u{2066}{s}\u{2069}")
}

/// A salary certificate or a salary transfer letter, from the contract in force on `today`.
pub async fn letter_data(
    db: &mut PgConnection,
    kind: Kind,
    employee: Uuid,
    lang: Lang,
    today: NaiveDate,
    reference: &str,
) -> Result<Value> {
    let ar = lang == Lang::Ar;
    let c = company(db).await?;
    let p = person(db, employee).await?;
    let k = sqlx::query!(
        "SELECT basic, housing, transport, other FROM contracts
          WHERE employee_id = $1 AND effective_from <= $2 AND (effective_to IS NULL OR effective_to >= $2)
          ORDER BY effective_from DESC LIMIT 1",
        employee,
        today
    )
    .fetch_optional(&mut *db)
    .await?
    .ok_or_else(|| AppError::conflict("no_contract", "There is no contract in force today."))?;
    let total = k.basic + k.housing + k.transport + k.other;
    let mut amounts = vec![json!({ "label": pick(ar, "Basic salary", "الراتب الأساسي"), "value": aed(k.basic) })];
    for (label_en, label_ar, v) in [
        ("Housing allowance", "بدل السكن", k.housing),
        ("Transport allowance", "بدل المواصلات", k.transport),
        ("Other allowances", "بدلات أخرى", k.other),
    ] {
        if v > Decimal::ZERO {
            amounts.push(json!({ "label": pick(ar, label_en, label_ar), "value": aed(v) }));
        }
    }
    let name = p.name.get(ar).to_owned();
    let (title_en, title_ar) = if p.female { ("Ms.", "السيدة") } else { ("Mr.", "السيد") };
    let (his_en, his_ar) = if p.female { ("Her", "راتبها") } else { ("His", "راتبه") };
    // Arabic verbs agree with the employee: "she works … and holds" or "he works … and holds".
    let (works_ar, holds_ar) = if p.female { ("تعمل", "وتشغل") } else { ("يعمل", "ويشغل") };
    let employee_ar = if p.female { "الموظفة" } else { "الموظف" };
    let company_name = c.name.get(ar).to_owned();
    let employed = if ar {
        format!(
            "نشهد بأن {title_ar} {name}، رقم الهوية الإماراتية {}، {works_ar} لدى {company_name} منذ {}، {holds_ar} حاليًا وظيفة {} في قسم {} بفرع {}.",
            ltr(&p.emirates_id),
            date(ar, p.join_date),
            p.job.ar,
            p.department.ar,
            p.branch.ar
        )
    } else {
        format!(
            "This is to certify that {title_en} {name}, holder of Emirates ID {}, has been employed with {company_name} since {} and currently holds the position of {} in the {} department of our {} branch.",
            p.emirates_id,
            date(ar, p.join_date),
            p.job.en,
            p.department.en,
            p.branch.en
        )
    };
    let (title, addressee, paragraphs, closing) = match kind {
        Kind::SalaryCertificate => (
            pick(ar, "Salary certificate", "شهادة راتب"),
            pick(ar, "To whom it may concern", "إلى من يهمه الأمر"),
            vec![
                employed,
                if ar {
                    format!("{his_ar} الشهري الحالي كما يلي:")
                } else {
                    format!("{his_en} current monthly salary is as follows:")
                },
            ],
            vec![if ar {
                format!("صدرت هذه الشهادة بناءً على طلب {employee_ar} لتقديمها لمن يهمه الأمر، دون أدنى مسؤولية على الشركة.")
            } else {
                "This certificate is issued at the employee's request, for whatever purpose it may serve, without any liability on the part of the company."
                    .into()
            }],
        ),
        _ => {
            let (bank, iban) = p.bank.clone().ok_or_else(|| AppError::conflict("no_bank", "There is no bank account on file."))?;
            (
                pick(ar, "Salary transfer letter", "خطاب تحويل الراتب"),
                if ar {
                    format!("السيد المدير\n{bank}\nالإمارات العربية المتحدة")
                } else {
                    format!("The Manager\n{bank}\nUnited Arab Emirates")
                },
                vec![employed, if ar { format!("{his_ar} الشهري كما يلي:") } else { format!("{his_en} monthly salary is as follows:") }],
                vec![
                    if ar {
                        format!(
                            "نتعهد بتحويل {his_ar} الشهري، ومستحقات نهاية الخدمة عند انتهائها، إلى الحساب رقم {} لدى مصرفكم، وبعدم تحويلهما إلى أي مصرف آخر قبل الحصول على خطاب براءة ذمة منكم.",
                            ltr(&iban)
                        )
                    } else {
                        format!(
                            "We undertake to transfer {} monthly salary, and the end-of-service benefits when the employment ends, to account {iban} with your bank, and not to transfer them to another bank without a clearance letter from you.",
                            his_en.to_lowercase()
                        )
                    },
                    if ar {
                        format!("صدر هذا الخطاب بناءً على طلب {employee_ar}.")
                    } else {
                        "This letter is issued at the employee's request.".into()
                    },
                ],
            )
        }
    };
    Ok(json!({
        "lang": lang.code(),
        "rtl": ar,
        "fonts": pdf::fonts(ar),
        "title": title,
        "company": company_json(&c, ar),
        "reference_label": pick(ar, "Reference", "المرجع"),
        "reference": reference,
        "date": date(ar, today),
        "addressee": addressee,
        "paragraphs": paragraphs,
        "amounts": amounts,
        "total_label": pick(ar, "Total monthly salary (AED)", "إجمالي الراتب الشهري (درهم)"),
        "total": aed(total),
        "closing": closing,
        "signatory": pick(ar, "Human Resources", "الموارد البشرية"),
        "signatory_title": c.name.get(ar),
        "stamp": pick(ar, "HR · VERIFIED", "الموارد البشرية · معتمد"),
        "notice": demo_notice(db, ar).await?,
        "footer": format!("Ratib · {reference}"),
    }))
}

pub struct Made {
    pub id: Uuid,
    pub file_name: String,
}

/// Makes the document of a request and stores it. Called by the job worker.
pub async fn make(db: &mut PgConnection, request: &Request, requested_by: Option<Uuid>, today: NaiveDate) -> Result<Made> {
    let id = Uuid::now_v7();
    let reference = format!("RTB-{}-{}", today.format("%Y%m"), &id.simple().to_string()[24..]);
    let (data, template, file_name) = match request.kind {
        Kind::Payslip => {
            let payslip = request.payslip_id.ok_or_else(|| AppError::invalid("payslip_id", "Which payslip?"))?;
            let (data, employee) = payslip_data(db, payslip, request.lang).await?;
            if employee != request.employee_id {
                return Err(AppError::not_found());
            }
            let period =
                sqlx::query_scalar!("SELECT r.period FROM payslips p JOIN payroll_runs r ON r.id = p.run_id WHERE p.id = $1", payslip)
                    .fetch_one(&mut *db)
                    .await?;
            (data, pdf::PAYSLIP, format!("payslip-{}-{}.pdf", ratib_engine::Period::of(period), request.lang.code()))
        }
        kind => {
            let data = letter_data(db, kind, request.employee_id, request.lang, today, &reference).await?;
            (data, pdf::LETTER, format!("{}-{}-{}.pdf", kind.code().replace('_', "-"), today, request.lang.code()))
        }
    };
    let bytes = tokio::task::spawn_blocking(move || pdf::render(template, &data, today))
        .await
        .map_err(|e| AppError::Internal(e.into()))?
        .map_err(AppError::Internal)?;
    let sha = hex::encode(Sha256::digest(&bytes));
    sqlx::query!(
        "INSERT INTO documents (id, kind, employee_id, payslip_id, lang, file_name, bytes, sha256, created_by) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        id,
        request.kind.code(),
        request.employee_id,
        request.payslip_id,
        request.lang.code(),
        file_name,
        bytes,
        sha,
        requested_by
    )
    .execute(&mut *db)
    .await?;
    Ok(Made { id, file_name })
}
