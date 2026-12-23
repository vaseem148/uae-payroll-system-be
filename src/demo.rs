//! The demo: Qandeel Engineering & Facilities L.L.C., a made-up Dubai firm with a branch in Abu Dhabi, about 120
//! made-up people, fourteen months of payroll that went through every step (calculated, reviewed, approved by
//! someone else, paid through WPS, locked), and the current month open, with the cases that make payroll hard.
//!
//! The story is written for a day, today in the UAE (`plan`): the open month is that day's month, the history is the
//! fourteen months before it, every fact of the open month lies before that day, and `fresh` writes the story again
//! when it no longer reaches yesterday. A fixed seed gives the same company to the fils for the same day. The history
//! goes through the same code as the app (`runs`, `wps`), so it is as real as what a user would do; only the times are
//! moved back to when each step would have happened. The audit log keeps the real time of seeding.

pub mod fresh;
mod plan;

pub use plan::{Holiday, Plan, hijri_to_gregorian, holidays};

use crate::{
    audit,
    auth::{self, Caller},
    payroll::{self, first_day},
    runs, wps,
};
use anyhow::Context;
use chrono::{DateTime, Datelike, Days, NaiveDate, NaiveTime, TimeZone, Utc};
use plan::{OFFICE_REST, day};
use ratib_engine::{Period, ids, leave::LeaveKind, rules::RuleSet};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde_json::json;
use sqlx::PgPool;
use std::{
    collections::{HashMap, HashSet},
    str::FromStr,
};
use uuid::Uuid;

/// An account of the demo: email, name in English and Arabic, roles, and the employee it belongs to.
type DemoUser = (&'static str, &'static str, &'static str, &'static [&'static str], Option<usize>);

/// The password of every demo account. The demo sign-in buttons do not need it.
pub const PASSWORD: &str = "Ratib!demo2026";

const PEOPLE: usize = 120;

/// SplitMix64: small, fast and the same everywhere.
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        if n == 0 { 0 } else { self.next() % n }
    }
    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + self.below((hi - lo + 1).max(1) as u64) as i64
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len() as u64) as usize]
    }
}

/// A time in Dubai (UTC+4), as UTC.
fn at(d: NaiveDate, hour: u32, minute: u32) -> DateTime<Utc> {
    Utc.from_utc_datetime(&d.and_time(NaiveTime::from_hms_opt(hour, minute, 0).unwrap_or_default())) - chrono::Duration::hours(4)
}

/// The seed's "now": the real time when the story is written for today, else noon of the story's day. Nothing of
/// the story is stamped later than this.
#[derive(Clone, Copy)]
struct Clock {
    now: DateTime<Utc>,
}

impl Clock {
    fn for_day(today: NaiveDate) -> Self {
        let real = Utc::now();
        Self { now: if crate::clock::uae(real).date() == today { real } else { at(today, 12, 0) } }
    }

    /// `t`, or now if `t` lies ahead.
    fn past(self, t: DateTime<Utc>) -> DateTime<Utc> {
        t.min(self.now)
    }
}

fn hours(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap_or_default()
}

struct Bank {
    name: &'static str,
    code: &'static str,
    routing: &'static str,
}

/// Made-up banks with made-up codes, so that no IBAN of the demo can belong to anybody.
const BANKS: [Bank; 4] = [
    Bank { name: "Saffron Bank", code: "081", routing: "808110101" },
    Bank { name: "Dune National Bank", code: "091", routing: "809110102" },
    Bank { name: "Mangrove Bank", code: "061", routing: "806110103" },
    Bank { name: "Pearl Coast Exchange", code: "095", routing: "809510104" },
];

type Name = (&'static str, &'static str);

/// Names by nationality, in English and in Arabic script. Every combination is made up.
struct Nation {
    code: &'static str,
    women: &'static [Name],
    men: &'static [Name],
    family: &'static [Name],
}

const NATIONS: [Nation; 11] = [
    Nation {
        code: "IN",
        women: &[("Anjali", "أنجالي"), ("Deepa", "ديبا"), ("Kavya", "كافيا"), ("Meera", "ميرا"), ("Lakshmi", "لاكشمي"), ("Sneha", "سنيها")],
        men: &[
            ("Arjun", "أرجون"),
            ("Vikram", "فيكرام"),
            ("Sanjay", "سانجاي"),
            ("Ravi", "رافي"),
            ("Anil", "أنيل"),
            ("Joseph", "جوزيف"),
            ("Manoj", "مانوج"),
            ("Pradeep", "براديب"),
        ],
        family: &[
            ("Sharma", "شارما"),
            ("Iyer", "أيير"),
            ("Reddy", "ريدي"),
            ("Krishnan", "كريشنان"),
            ("Thomas", "توماس"),
            ("Varghese", "فارغيز"),
            ("Das", "داس"),
            ("Kurian", "كوريان"),
        ],
    },
    Nation {
        code: "PK",
        women: &[("Sana", "سناء"), ("Hira", "حرا"), ("Ayesha", "عائشة")],
        men: &[("Usman", "عثمان"), ("Imran", "عمران"), ("Faisal", "فيصل"), ("Zubair", "زبير"), ("Kamran", "كامران"), ("Adnan", "عدنان")],
        family: &[("Malik", "مالك"), ("Siddiqui", "صديقي"), ("Butt", "بت"), ("Javed", "جاويد"), ("Chaudhry", "تشودري")],
    },
    Nation {
        code: "PH",
        women: &[("Angelica", "أنجليكا"), ("Maricel", "ماريسيل"), ("Joy", "جوي"), ("Rowena", "روينا")],
        men: &[("Mark", "مارك"), ("Jose", "خوسيه"), ("Rommel", "روميل"), ("Jerome", "جيروم"), ("Arnel", "أرنيل")],
        family: &[("Santos", "سانتوس"), ("Cruz", "كروز"), ("Garcia", "غارسيا"), ("Mendoza", "ميندوزا"), ("Villanueva", "فيلانويفا")],
    },
    Nation {
        code: "EG",
        women: &[("Mona", "منى"), ("Heba", "هبة"), ("Nour", "نور")],
        men: &[("Karim", "كريم"), ("Tarek", "طارق"), ("Mostafa", "مصطفى"), ("Hany", "هاني")],
        family: &[("Saleh", "صالح"), ("Hassan", "حسن"), ("Abdelaziz", "عبد العزيز"), ("Shawky", "شوقي")],
    },
    Nation {
        code: "JO",
        women: &[("Lina", "لينا"), ("Dana", "دانة")],
        men: &[("Rami", "رامي"), ("Khaled", "خالد"), ("Yazan", "يزن")],
        family: &[("Khoury", "خوري"), ("Nasser", "ناصر"), ("Abu Zaid", "أبو زيد")],
    },
    Nation {
        code: "LB",
        women: &[("Rana", "رنا"), ("Maya", "مايا")],
        men: &[("Georges", "جورج"), ("Fadi", "فادي")],
        family: &[("Aoun", "عون"), ("Saab", "صعب"), ("Khalil", "خليل")],
    },
    Nation {
        code: "NP",
        women: &[("Gita", "غيتا")],
        men: &[("Sunil", "سونيل"), ("Ram", "رام"), ("Bishnu", "بيشنو"), ("Dipak", "ديباك")],
        family: &[("Gurung", "غورونغ"), ("Thapa", "ثابا"), ("Tamang", "تامانغ"), ("Rai", "راي")],
    },
    Nation {
        code: "BD",
        women: &[("Nasrin", "نسرين")],
        men: &[("Rafiq", "رفيق"), ("Shahid", "شهيد"), ("Mizanur", "ميزانور")],
        family: &[("Hossain", "حسين"), ("Islam", "إسلام"), ("Uddin", "الدين")],
    },
    Nation {
        code: "LK",
        women: &[("Dilini", "ديليني")],
        men: &[("Nuwan", "نوان"), ("Chaminda", "تشاميندا")],
        family: &[("Perera", "بيريرا"), ("Fernando", "فرناندو"), ("Silva", "سيلفا")],
    },
    Nation {
        code: "GB",
        women: &[("Emily", "إميلي"), ("Sophie", "صوفي")],
        men: &[("Oliver", "أوليفر"), ("Thomas", "توماس")],
        family: &[("Bennett", "بينيت"), ("Hughes", "هيوز"), ("Clarke", "كلارك")],
    },
    Nation {
        code: "KE",
        women: &[("Grace", "غريس")],
        men: &[("Peter", "بيتر"), ("Brian", "براين")],
        family: &[("Otieno", "أوتينو"), ("Mwangi", "موانغي"), ("Kamau", "كاماو")],
    },
];

/// A job: title, Arabic title, grade (1 site staff … 5 head).
type Job = (&'static str, &'static str, u8);

struct Dept {
    code: &'static str,
    name: &'static str,
    name_ar: &'static str,
    centre: &'static str,
    jobs: &'static [Job],
    /// Share of the people, out of 100.
    share: u64,
}

const DEPTS: [Dept; 9] = [
    Dept {
        code: "MEP",
        name: "MEP Services",
        name_ar: "الخدمات الكهروميكانيكية",
        centre: "CC-110",
        share: 25,
        jobs: &[
            ("HVAC Technician", "فني تكييف", 1),
            ("Electrician", "كهربائي", 1),
            ("Plumber", "سباك", 1),
            ("MEP Supervisor", "مشرف كهروميكانيك", 3),
            ("MEP Engineer", "مهندس كهروميكانيك", 4),
        ],
    },
    Dept {
        code: "FM",
        name: "Facilities Management",
        name_ar: "إدارة المرافق",
        centre: "CC-120",
        share: 25,
        jobs: &[
            ("Facilities Technician", "فني مرافق", 1),
            ("Cleaning Supervisor", "مشرف نظافة", 2),
            ("Site Coordinator", "منسق موقع", 2),
            ("Facilities Team Lead", "قائد فريق المرافق", 3),
        ],
    },
    Dept {
        code: "CIV",
        name: "Civil Works",
        name_ar: "الأعمال المدنية",
        centre: "CC-130",
        share: 15,
        jobs: &[("Mason", "بنّاء", 1), ("Carpenter", "نجار", 1), ("Site Foreman", "رئيس عمال", 2), ("Civil Engineer", "مهندس مدني", 4)],
    },
    Dept {
        code: "PRJ",
        name: "Projects & Engineering",
        name_ar: "المشاريع والهندسة",
        centre: "CC-150",
        share: 8,
        jobs: &[("Draughtsman", "رسام هندسي", 2), ("Project Engineer", "مهندس مشاريع", 4), ("Project Manager", "مدير مشاريع", 5)],
    },
    Dept {
        code: "HSE",
        name: "Health, Safety & Environment",
        name_ar: "الصحة والسلامة والبيئة",
        centre: "CC-140",
        share: 5,
        jobs: &[("Safety Officer", "مسؤول سلامة", 3), ("HSE Engineer", "مهندس صحة وسلامة", 4)],
    },
    Dept {
        code: "PRC",
        name: "Procurement & Stores",
        name_ar: "المشتريات والمخازن",
        centre: "CC-240",
        share: 7,
        jobs: &[("Storekeeper", "أمين مخزن", 2), ("Buyer", "مسؤول مشتريات", 3)],
    },
    Dept {
        code: "FIN",
        name: "Finance",
        name_ar: "المالية",
        centre: "CC-210",
        share: 5,
        jobs: &[("Accountant", "محاسب", 3), ("Senior Accountant", "محاسب أول", 4)],
    },
    Dept {
        code: "HR",
        name: "Human Resources",
        name_ar: "الموارد البشرية",
        centre: "CC-220",
        share: 4,
        jobs: &[("HR Assistant", "مساعد موارد بشرية", 2), ("PRO", "مندوب علاقات حكومية", 2)],
    },
    Dept {
        code: "ADM",
        name: "Administration & IT",
        name_ar: "الإدارة وتقنية المعلومات",
        centre: "CC-250",
        share: 6,
        jobs: &[("Office Administrator", "مسؤول إداري", 2), ("IT Support Engineer", "مهندس دعم تقني", 3), ("Driver", "سائق", 1)],
    },
];

/// A person of the demo, before it goes to the database.
struct Seed {
    id: Uuid,
    no: String,
    name: String,
    name_ar: String,
    email: String,
    nationality: &'static str,
    female: bool,
    birth: NaiveDate,
    branch: usize,
    dept: usize,
    job: Job,
    join: NaiveDate,
    last_day: Option<(NaiveDate, &'static str)>,
    basic: Decimal,
    housing: Decimal,
    transport: Decimal,
    other: Decimal,
    air_ticket: Decimal,
    bank: usize,
    pension: Option<&'static str>,
    manager: Option<usize>,
}

impl Seed {
    /// Site staff work six days and rest on Friday; offices rest on Saturday and Sunday. 0 = Monday.
    fn rest_days(&self) -> Vec<u32> {
        if self.site() { vec![4] } else { vec![5, 6] }
    }
    fn site(&self) -> bool {
        self.job.2 <= 2 && matches!(DEPTS[self.dept].code, "MEP" | "FM" | "CIV")
    }
    fn works_on(&self, d: NaiveDate) -> bool {
        !self.rest_days().contains(&d.weekday().num_days_from_monday())
    }
    fn employed(&self, d: NaiveDate) -> bool {
        self.join <= d && self.last_day.is_none_or(|l| d <= l.0)
    }
}

/// The annual leave of the story, kept while it is written: how much each person has been given, so that no leave
/// goes beyond what was earned by its first day, and the days each person is away (yearly leave, and the sick and
/// maternity leave of the story), so that nobody is on a timesheet while away.
struct LeaveBook {
    rules: RuleSet,
    taken: HashMap<Uuid, i32>,
    away: HashMap<Uuid, Vec<(NaiveDate, NaiveDate)>>,
}

impl LeaveBook {
    fn new(rules: RuleSet) -> Self {
        Self { rules, taken: HashMap::new(), away: HashMap::new() }
    }

    /// The story's own leave, known before the months are written: Ahmed Fahmy's sick leave and the maternity leave.
    fn story(&mut self, plan: &Plan, people: &[Seed]) {
        for span in plan.ahmed_sick() {
            self.away.entry(people[AHMED].id).or_default().push(span);
        }
        if let Some(i) = mother(plan, people) {
            self.away.entry(people[i].id).or_default().push(plan.maternity());
        }
    }

    /// Whether `p` is away on `d`.
    fn away(&self, p: &Seed, d: NaiveDate) -> bool {
        self.away.get(&p.id).is_some_and(|l| l.iter().any(|(a, b)| *a <= d && d <= *b))
    }

    /// Whether `p` has earned `days` more days of annual leave by `on`.
    fn allows(&self, p: &Seed, on: NaiveDate, days: i32) -> bool {
        let earned = ratib_engine::leave::annual_accrued(&self.rules, p.join, on, 0).days;
        Decimal::from(self.taken.get(&p.id).copied().unwrap_or(0) + days) <= earned
    }

    fn take(&mut self, p: &Seed, days: i32) {
        *self.taken.entry(p.id).or_default() += days;
    }

    /// Everybody's main leave of each year, from joining up to the open month (`Plan::yearly_leave`), asked a month
    /// ahead. Written before the months, so the history's runs see it. Leave before the fourteen months comes from the
    /// records the company kept before Ratib: nobody of Ratib decided on it.
    async fn yearly(&mut self, db: &PgPool, plan: &Plan, people: &[Seed], hr: &[Caller; 2], clock: Clock) -> anyhow::Result<usize> {
        let mother = mother(plan, people);
        // The leave, by who of HR decides on it (employee, first day, last day, days).
        let mut rows: [Vec<(Uuid, NaiveDate, NaiveDate, i32)>; 2] = [Vec::new(), Vec::new()];
        for (i, p) in people.iter().enumerate() {
            // The days of the history's story stay free: Ahmed Fahmy's sick leave, Bilal Qureshi's holiday shift, the
            // maternity leave.
            let avoid = if i == AHMED {
                let [(sick, _), _] = plan.ahmed_sick();
                Some((sick - Days::new(7), plan.open.start()))
            } else if i == BILAL {
                let (shift, _) = plan.bilal_holiday();
                Some((shift - Days::new(3), shift + Days::new(3)))
            } else if mother == Some(i) {
                let (from, to) = plan.maternity();
                Some((from - Days::new(30), to + Days::new(30)))
            } else {
                None
            };
            for (from, to, n) in plan.yearly_leave(i, p.join, p.last_day.map(|l| l.0), &p.rest_days(), &self.rules, avoid) {
                rows[decider(hr, p)].push((p.id, from, to, n));
                self.take(p, n);
                self.away.entry(p.id).or_default().push((from, to));
            }
        }
        let mut written = 0;
        for (rows, hr) in rows.iter().zip(hr) {
            written += Self::write(db, rows, hr, plan.first.start(), clock).await?;
        }
        Ok(written)
    }

    /// Approved annual leave decided by `hr` (employee, first day, last day, days), asked a month ahead; leave that
    /// starts before `first` has no decider: it comes from the records kept before Ratib.
    async fn write(
        db: &PgPool,
        rows: &[(Uuid, NaiveDate, NaiveDate, i32)],
        hr: &Caller,
        first: NaiveDate,
        clock: Clock,
    ) -> anyhow::Result<usize> {
        let ids: Vec<Uuid> = rows.iter().map(|_| Uuid::now_v7()).collect();
        let employees: Vec<Uuid> = rows.iter().map(|r| r.0).collect();
        let starts: Vec<NaiveDate> = rows.iter().map(|r| r.1).collect();
        let ends: Vec<NaiveDate> = rows.iter().map(|r| r.2).collect();
        let days: Vec<i32> = rows.iter().map(|r| r.3).collect();
        let asked: Vec<DateTime<Utc>> = rows.iter().map(|r| clock.past(at(r.1 - Days::new(30), 9, 5))).collect();
        let decided: Vec<DateTime<Utc>> = rows.iter().map(|r| clock.past(at(r.1 - Days::new(27), 11, 20))).collect();
        sqlx::query!(
            "INSERT INTO leave_requests (id, employee_id, kind, start_date, end_date, days, status, reason, decided_by, decided_at,
                                         decision_note, created_at)
             SELECT id, employee_id, 'annual', start_date, end_date, days, 'approved', 'Annual leave',
                    CASE WHEN start_date < $9 THEN NULL ELSE $6::uuid END, decided_at,
                    CASE WHEN start_date < $9 THEN 'From the leave records kept before Ratib.' ELSE '' END, created_at
               FROM unnest($1::uuid[], $2::uuid[], $3::date[], $4::date[], $5::int[], $7::timestamptz[], $8::timestamptz[])
                    AS t (id, employee_id, start_date, end_date, days, decided_at, created_at)",
            &ids,
            &employees,
            &starts,
            &ends,
            &days,
            hr.id,
            &decided,
            &asked,
            first
        )
        .execute(db)
        .await?;
        Ok(ids.len())
    }
}

/// Which of the two HR people decides on `p`'s leave: the first, except on her own leave, which the second decides
/// (nobody decides on their own leave).
fn decider(hr: &[Caller; 2], p: &Seed) -> usize {
    usize::from(hr[0].employee_id == Some(p.id))
}

/// The woman whose maternity leave is in the history.
fn mother(plan: &Plan, people: &[Seed]) -> Option<usize> {
    let senior = plan.first.plus(-21).start();
    people
        .iter()
        .enumerate()
        .skip(JAMES + 1)
        .find(|(_, p)| p.female && p.job.2 <= 3 && p.join < senior && p.last_day.is_none())
        .map(|(i, _)| i)
}

/// Whether the timesheet has `employee` at work on any day from `from` to `to`.
async fn worked(db: &PgPool, employee: Uuid, from: NaiveDate, to: NaiveDate) -> anyhow::Result<bool> {
    Ok(sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT 1 FROM time_entries WHERE employee_id = $1 AND work_date BETWEEN $2 AND $3) AS "e!""#,
        employee,
        from,
        to
    )
    .fetch_one(db)
    .await?)
}

fn round_to(d: Decimal, step: i64) -> Decimal {
    let s = Decimal::from(step);
    (d / s).round() * s
}

/// Basic, housing, transport, other, yearly air ticket for a grade.
fn pay(dice: &mut Dice, grade: u8) -> (Decimal, Decimal, Decimal, Decimal, Decimal) {
    let (lo, hi, housing_share, transport) = match grade {
        1 => (1_600, 3_200, Decimal::ZERO, 300),
        2 => (3_500, 6_000, dec!(0.35), 500),
        3 => (6_500, 11_000, dec!(0.40), 800),
        4 => (11_000, 18_000, dec!(0.40), 1_000),
        _ => (20_000, 30_000, dec!(0.40), 1_500),
    };
    let basic = round_to(Decimal::from(dice.range(lo, hi)), 50);
    // Site staff live in company accommodation: no housing allowance.
    let housing = round_to(basic * housing_share, 50);
    let other = if grade >= 3 && dice.chance(40) { round_to(Decimal::from(dice.range(300, 1_500)), 50) } else { Decimal::ZERO };
    let ticket = if grade >= 2 { round_to(Decimal::from(dice.range(1_800, 4_500)), 100) } else { dec!(1500) };
    (basic, housing, Decimal::from(transport), other, ticket)
}

fn email(name: &str, taken: &mut HashSet<String>) -> String {
    let base = name.to_lowercase().split_whitespace().collect::<Vec<_>>().join(".");
    let mut candidate = format!("{base}@qandeel.demo");
    let mut n = 2;
    while !taken.insert(candidate.clone()) {
        candidate = format!("{base}{n}@qandeel.demo");
        n += 1;
    }
    candidate
}

fn dept_index(code: &str) -> usize {
    DEPTS.iter().position(|d| d.code == code).unwrap_or(0)
}

fn job_of(code: &str, title: &str) -> Job {
    DEPTS[dept_index(code)].jobs.iter().find(|j| j.0 == title).copied().unwrap_or(("Officer", "موظف", 3))
}

/// A person of the story: fixed name, place and pay, so that the story stays the same.
struct Fixed {
    name: &'static str,
    name_ar: &'static str,
    nationality: &'static str,
    female: bool,
    branch: usize,
    dept: &'static str,
    job: Job,
    join: NaiveDate,
    pay: [i64; 3],
    pension: Option<&'static str>,
}

#[allow(clippy::too_many_arguments)]
fn fixed(
    name: &'static str,
    name_ar: &'static str,
    nationality: &'static str,
    female: bool,
    branch: usize,
    dept: &'static str,
    job: Job,
    join: NaiveDate,
    pay: [i64; 3],
    pension: Option<&'static str>,
) -> Fixed {
    Fixed { name, name_ar, nationality, female, branch, dept, job, join, pay, pension }
}

// Indexes of the people of the story in `people()`.
const AISHA: usize = 0;
const OMAR: usize = 1;
const LAYLA: usize = 2;
const ROHAN: usize = 3;
const PRIYA: usize = 4;
const SURESH: usize = 5;
const BILAL: usize = 6;
const AHMED: usize = 7;
const PAOLO: usize = 8;
const SAEED: usize = 9;
const SHAMMA: usize = 11;
const MARIAM: usize = 12;
const RAHUL: usize = 13;
const JAMES: usize = 15;

fn story(plan: &Plan) -> Vec<Fixed> {
    vec![
        fixed(
            "Aisha Rahman",
            "عائشة رحمن",
            "IN",
            true,
            0,
            "HR",
            ("HR Manager", "مديرة الموارد البشرية", 5),
            day(2016, 9, 4),
            [22_000, 9_000, 1_500],
            None,
        ),
        fixed(
            "Omar Haddad",
            "عمر حداد",
            "JO",
            false,
            0,
            "FIN",
            ("Finance Manager", "مدير المالية", 5),
            day(2015, 2, 15),
            [26_000, 10_000, 1_500],
            None,
        ),
        fixed(
            "Layla Mansour",
            "ليلى منصور",
            "EG",
            true,
            0,
            "FIN",
            ("Financial Controller", "مراقبة مالية", 4),
            day(2018, 6, 10),
            [17_500, 7_000, 1_000],
            None,
        ),
        fixed(
            "Rohan Mehta",
            "روهان ميهتا",
            "IN",
            false,
            0,
            "HR",
            ("HR Officer", "مسؤول موارد بشرية", 3),
            day(2021, 1, 17),
            [9_500, 3_800, 800],
            None,
        ),
        fixed(
            "Priya Nair",
            "بريا ناير",
            "IN",
            true,
            0,
            "FM",
            job_of("FM", "Facilities Team Lead"),
            day(2019, 4, 7),
            [12_000, 4_800, 1_000],
            None,
        ),
        fixed(
            "Suresh Pillai",
            "سوريش بيلاي",
            "IN",
            false,
            0,
            "FM",
            job_of("FM", "Facilities Technician"),
            day(2019, 3, 10),
            [3_200, 0, 300],
            None,
        ),
        fixed(
            "Bilal Qureshi",
            "بلال قريشي",
            "PK",
            false,
            0,
            "MEP",
            job_of("MEP", "HVAC Technician"),
            day(2020, 11, 1),
            [2_800, 0, 300],
            None,
        ),
        fixed(
            "Ahmed Fahmy",
            "أحمد فهمي",
            "EG",
            false,
            1,
            "CIV",
            job_of("CIV", "Site Foreman"),
            plan.ahmed_join(),
            [5_400, 1_900, 500],
            None,
        ),
        fixed(
            "Paolo Reyes",
            "باولو رييس",
            "PH",
            false,
            0,
            "FM",
            job_of("FM", "Site Coordinator"),
            day(2022, 5, 9),
            [4_600, 1_600, 500],
            None,
        ),
        fixed(
            "Saeed Al Mazrouei",
            "سعيد المزروعي",
            "AE",
            false,
            0,
            "PRJ",
            job_of("PRJ", "Project Engineer"),
            day(2024, 3, 3),
            [18_000, 7_200, 1_500],
            Some("gpssa_2023"),
        ),
        fixed(
            "Hamdan Al Ketbi",
            "حمدان الكتبي",
            "AE",
            false,
            0,
            "HSE",
            ("HSE Manager", "مدير الصحة والسلامة", 5),
            day(2014, 10, 12),
            [24_000, 9_600, 1_500],
            Some("gpssa_1999"),
        ),
        fixed(
            "Shamma Al Nuaimi",
            "شمّة النعيمي",
            "AE",
            true,
            1,
            "PRJ",
            job_of("PRJ", "Project Engineer"),
            day(2025, 2, 16),
            [16_500, 6_600, 1_500],
            Some("adpf_2023"),
        ),
        fixed(
            "Mariam Al Shamsi",
            "مريم الشامسي",
            "AE",
            true,
            0,
            "HR",
            ("HR Officer", "مسؤولة موارد بشرية", 3),
            day(2025, 9, 1),
            [13_000, 5_200, 1_000],
            Some("gpssa_2023"),
        ),
        fixed(
            "Rahul Menon",
            "راهول مينون",
            "IN",
            false,
            0,
            "MEP",
            job_of("MEP", "MEP Engineer"),
            day(2018, 1, 14),
            [14_000, 5_600, 1_000],
            None,
        ),
        fixed(
            "Kristine Bautista",
            "كريستين باوتيستا",
            "PH",
            true,
            1,
            "FM",
            job_of("FM", "Site Coordinator"),
            plan.kristine_join(),
            [4_500, 1_600, 500],
            None,
        ),
        fixed(
            "James Walker",
            "جيمس ووكر",
            "GB",
            false,
            0,
            "PRJ",
            ("General Manager", "المدير العام", 5),
            day(2012, 5, 6),
            [32_000, 12_000, 2_000],
            None,
        ),
    ]
}

/// The people of the story, then everybody else, 120 in all.
fn people(plan: &Plan) -> Vec<Seed> {
    let mut dice = Dice(0x5241_5449_4232_3032);
    let mut taken = HashSet::new();
    let mut all: Vec<Seed> = Vec::with_capacity(PEOPLE);
    let id_of = |n: usize| Uuid::from_u128(0x0000_0000_0000_4000_8000_0000_0000_0000 | (n as u128 + 1));
    let story = story(plan);
    let fixed_count = story.len();
    for f in story {
        let n = all.len();
        all.push(Seed {
            id: id_of(n),
            no: format!("QEF{}", 1001 + n),
            name: f.name.into(),
            name_ar: f.name_ar.into(),
            email: email(f.name, &mut taken),
            nationality: f.nationality,
            female: f.female,
            birth: day(dice.range(1972, 1996) as i32, dice.range(1, 12) as u32, dice.range(1, 28) as u32),
            branch: f.branch,
            dept: dept_index(f.dept),
            job: f.job,
            join: f.join,
            last_day: None,
            basic: Decimal::from(f.pay[0]),
            housing: Decimal::from(f.pay[1]),
            transport: Decimal::from(f.pay[2]),
            other: Decimal::ZERO,
            air_ticket: if f.job.2 == 1 { dec!(1500) } else { dec!(3200) },
            bank: n % BANKS.len(),
            pension: f.pension,
            manager: None,
        });
    }

    // Everybody else, spread over departments by share, nationalities as on a UAE site, two branches.
    let mut tries = 0;
    while all.len() < PEOPLE && tries < 2_000 {
        tries += 1;
        let mut roll = dice.below(100);
        let mut d = 1;
        for (i, x) in DEPTS.iter().enumerate() {
            if roll < x.share {
                d = i;
                break;
            }
            roll -= x.share;
        }
        let job = dice.pick(DEPTS[d].jobs);
        let nation = &NATIONS[match dice.below(100) {
            0..=37 => 0,
            38..=51 => 1,
            52..=63 => 2,
            64..=70 => 3,
            71..=74 => 4,
            75..=77 => 5,
            78..=86 => 6,
            87..=91 => 7,
            92..=94 => 8,
            95..=97 => 9,
            _ => 10,
        }];
        // More men on site, as in the trade; offices are mixed.
        let female = if job.2 >= 2 { dice.chance(35) } else { dice.chance(3) };
        let (first, first_ar) = if female { dice.pick(nation.women) } else { dice.pick(nation.men) };
        let (family, family_ar) = dice.pick(nation.family);
        let name = format!("{first} {family}");
        if all.iter().any(|p| p.name == name) {
            continue;
        }
        let (basic, housing, transport, other, ticket) = pay(&mut dice, job.2);
        let n = all.len();
        // Most joined between 2012 and 2024; every eighth joined during the fourteen months of history.
        let join = if n % 8 == 3 {
            plan.first.plus(dice.below(13) as i32).start() + Days::new(dice.below(25))
        } else {
            day(dice.range(2012, 2024) as i32, dice.range(1, 12) as u32, dice.range(1, 28) as u32)
        };
        all.push(Seed {
            id: id_of(n),
            no: format!("QEF{}", 1001 + n),
            email: email(&name, &mut taken),
            name,
            name_ar: format!("{first_ar} {family_ar}"),
            nationality: nation.code,
            female,
            birth: day(dice.range(1970, 2001) as i32, dice.range(1, 12) as u32, dice.range(1, 28) as u32),
            branch: usize::from(dice.chance(30)),
            dept: d,
            job,
            join,
            last_day: None,
            basic,
            housing,
            transport,
            other,
            air_ticket: ticket,
            bank: dice.below(BANKS.len() as u64) as usize,
            pension: None,
            manager: None,
        });
    }

    // A few left during the history: resignations and contracts that ended.
    let leavers = plan.leavers();
    let mut next = 0;
    for p in all.iter_mut().skip(fixed_count) {
        if next < leavers.len() && p.join < day(2023, 1, 1) && p.no.ends_with('7') {
            p.last_day = Some(leavers[next]);
            next += 1;
        }
    }

    // Who manages whom: the most senior person of each department, under the general manager; Priya Nair leads a
    // team of her own in Facilities.
    let settled = plan.first.plus(-9).start();
    let mut head: Vec<Option<usize>> = vec![None; DEPTS.len()];
    head[dept_index("HR")] = Some(AISHA);
    head[dept_index("FIN")] = Some(OMAR);
    for (i, p) in all.iter().enumerate() {
        if i == JAMES || i == PRIYA || p.last_day.is_some() || p.join > settled {
            continue;
        }
        let slot = &mut head[p.dept];
        match *slot {
            None => *slot = Some(i),
            Some(j) if j != AISHA && j != OMAR && (p.job.2, std::cmp::Reverse(p.join)) > (all[j].job.2, std::cmp::Reverse(all[j].join)) => {
                *slot = Some(i)
            }
            _ => {}
        }
    }
    let fm = dept_index("FM");
    let mut team = 0;
    let managers: Vec<Option<usize>> = all
        .iter()
        .enumerate()
        .map(|(i, p)| {
            if i == JAMES {
                None
            } else if head[p.dept] == Some(i) {
                Some(JAMES)
            } else if i == SURESH || (p.dept == fm && i != PRIYA && p.job.2 <= 2 && p.branch == 0 && team < 8) {
                team += 1;
                Some(PRIYA)
            } else {
                head[p.dept].or(Some(JAMES))
            }
        })
        .collect();
    for (p, manager) in all.iter_mut().zip(managers) {
        p.manager = manager;
    }
    all[LAYLA].manager = Some(OMAR);
    all[ROHAN].manager = Some(AISHA);
    all[MARIAM].manager = Some(AISHA);
    all
}

async fn caller(db: &PgPool, email: &str) -> anyhow::Result<Caller> {
    let id = sqlx::query_scalar!("SELECT id FROM users WHERE email = $1", email).fetch_one(db).await?;
    let mut conn = db.acquire().await?;
    Ok(auth::caller_by_id(&mut conn, id).await?)
}

/// Writes the story for `today` into an empty, migrated database. Use [`fresh::write`], which also keeps the row in
/// `demo_state` that says whether the story is finished.
pub(crate) async fn seed(db: &PgPool, today: NaiveDate) -> anyhow::Result<()> {
    let started = std::time::Instant::now();
    let plan = Plan::for_day(today);
    let clock = Clock::for_day(today);
    audit::system(
        db,
        "demo.seed",
        "company",
        "",
        None,
        json!({
            "note": "Demo data: a fictional company and fictional people. The history went through the normal run steps; their times were moved back.",
            "story_day": today,
            "open_month": plan.open,
        }),
    )
    .await?;
    sqlx::query!(
        "INSERT INTO company (name, name_ar, trade_licence, address, address_ar) VALUES ($1, $2, $3, $4, $5)",
        "Qandeel Engineering & Facilities L.L.C.",
        "قنديل للهندسة وإدارة المرافق ش.ذ.م.م",
        "DEMO-1184420",
        "Al Quoz Industrial Area 3, Dubai, United Arab Emirates",
        "منطقة القوز الصناعية 3، دبي، الإمارات العربية المتحدة"
    )
    .execute(db)
    .await?;
    payroll::install_rule_sets(&mut *db.acquire().await?).await?;
    for h in &plan.holidays {
        sqlx::query!(
            "INSERT INTO holidays (day, name, name_ar, hijri, confirmed) VALUES ($1, $2, $3, $4, $5)",
            h.day,
            h.name,
            h.name_ar,
            h.hijri,
            h.confirmed
        )
        .execute(db)
        .await?;
    }

    let branches = [
        (Uuid::from_u128(0xB1), "DXB", "Dubai · Al Quoz", "دبي · القوز", "Dubai", "1000000245871"),
        (Uuid::from_u128(0xB2), "AUH", "Abu Dhabi · Mussafah", "أبوظبي · مصفح", "Abu Dhabi", "1000000318462"),
    ];
    for (i, (id, code, name, name_ar, emirate, establishment)) in branches.iter().enumerate() {
        let b = &BANKS[i];
        let iban = ids::iban_ae(b.code, &format!("{:016}", 9_000_000_000_000_000u64 + i as u64 * 7_777_777)).context("iban")?;
        sqlx::query!(
            "INSERT INTO branches (id, code, name, name_ar, emirate, establishment_id, bank_name, bank_routing_code, bank_iban)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
            id,
            code,
            name,
            name_ar,
            emirate,
            establishment,
            b.name,
            b.routing,
            iban
        )
        .execute(db)
        .await?;
    }
    let dept_ids: Vec<Uuid> = (0..DEPTS.len()).map(|i| Uuid::from_u128(0xD0 + i as u128)).collect();
    for (i, d) in DEPTS.iter().enumerate() {
        sqlx::query!(
            "INSERT INTO departments (id, code, name, name_ar, cost_centre) VALUES ($1, $2, $3, $4, $5)",
            dept_ids[i],
            d.code,
            d.name,
            d.name_ar,
            d.centre
        )
        .execute(db)
        .await?;
    }

    let people = people(&plan);
    let mut dice = Dice(0x00C0_FFEE);
    let raised_on = plan.raise_on();
    let raise_note = format!("Annual increment, {}", Period::of(raised_on).label().en);
    for (i, p) in people.iter().enumerate() {
        let person_id = format!("10{:012}", 4_250_000_000u64 + i as u64 * 7_919);
        let labour_card = format!("{:09}", 112_400_000 + i * 3_571);
        let emirates_id = ids::emirates_id(p.birth.year() as u16, 1_200_000 + (i as u32) * 7_717);
        let phone = format!("+9715{}{:07}", [0, 2, 5, 6, 8][i % 5], 3_100_000 + i * 4_111);
        let probation_end = p.join.checked_add_months(chrono::Months::new(6)).and_then(|d| d.pred_opt());
        sqlx::query!(
            "INSERT INTO employees (id, employee_no, name, name_ar, email, phone, nationality, uae_national, gender, birth_date, branch_id,
                                    department_id, job_title, job_title_ar, person_id, labour_card_no, emirates_id, join_date, probation_end,
                                    last_day, exit_reason, pension_scheme)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22)",
            p.id,
            p.no,
            p.name,
            p.name_ar,
            p.email,
            phone,
            p.nationality,
            p.nationality == "AE",
            if p.female { "female" } else { "male" },
            p.birth,
            branches[p.branch].0,
            dept_ids[p.dept],
            p.job.0,
            p.job.1,
            person_id,
            labour_card,
            emirates_id,
            p.join,
            probation_end,
            p.last_day.map(|l| l.0),
            p.last_day.map(|l| l.1),
            p.pension
        )
        .execute(db)
        .await?;
        let bank = &BANKS[p.bank];
        let iban =
            ids::iban_ae(bank.code, &format!("{:016}", 1_000_000_000_000_000u64 + (i as u64 + 1) * 104_729_000_003)).context("iban")?;
        sqlx::query!(
            "INSERT INTO bank_accounts (employee_id, bank_name, iban, routing_code) VALUES ($1, $2, $3, $4)",
            p.id,
            bank.name,
            iban,
            bank.routing
        )
        .execute(db)
        .await?;
        // The longer-serving got a raise in the seventh month of the history: two contract versions.
        let rest: Vec<i16> = p.rest_days().into_iter().map(|d| d as i16).collect();
        let raised = p.join.checked_add_months(chrono::Months::new(24)).is_some_and(|d| d < raised_on) && i != RAHUL && dice.chance(70);
        if raised {
            let factor = dec!(0.93);
            sqlx::query!(
                "INSERT INTO contracts (id, employee_id, version, effective_from, effective_to, basic, housing, transport, other, rest_days,
                                        air_ticket_annual, note, created_at)
                 VALUES ($1, $2, 1, $3, $4, $5, $6, $7, $8, $9, $10, 'Contract as last renewed', $11)",
                Uuid::now_v7(),
                p.id,
                p.join,
                raised_on.pred_opt(),
                round_to(p.basic * factor, 50),
                round_to(p.housing * factor, 50),
                p.transport,
                p.other,
                &rest,
                p.air_ticket,
                clock.past(at(p.join, 9, 0))
            )
            .execute(db)
            .await?;
        }
        let from = if raised { raised_on } else { p.join };
        sqlx::query!(
            "INSERT INTO contracts (id, employee_id, version, effective_from, basic, housing, transport, other, rest_days, air_ticket_annual,
                                    note, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
            Uuid::now_v7(),
            p.id,
            if raised { 2 } else { 1 },
            from,
            p.basic,
            p.housing,
            p.transport,
            p.other,
            &rest,
            p.air_ticket,
            if raised { raise_note.as_str() } else { "Contract at joining" },
            clock.past(at(from.min(plan.open.start()), 9, 0))
        )
        .execute(db)
        .await?;
    }
    for p in &people {
        if let Some(m) = p.manager {
            sqlx::query!("UPDATE employees SET manager_id = $2 WHERE id = $1", p.id, people[m].id).execute(db).await?;
        }
    }

    // The users: two in HR, two finance approvers, a team lead, an auditor from outside.
    let hash = auth::hash_password(PASSWORD.to_owned()).await?;
    let users: [DemoUser; 6] = [
        ("aisha.rahman@qandeel.demo", "Aisha Rahman", "عائشة رحمن", &["hr", "employee"], Some(AISHA)),
        ("omar.haddad@qandeel.demo", "Omar Haddad", "عمر حداد", &["finance", "employee"], Some(OMAR)),
        ("layla.mansour@qandeel.demo", "Layla Mansour", "ليلى منصور", &["finance", "employee"], Some(LAYLA)),
        ("rohan.mehta@qandeel.demo", "Rohan Mehta", "روهان ميهتا", &["hr", "employee"], Some(ROHAN)),
        ("priya.nair@qandeel.demo", "Priya Nair", "بريا ناير", &["employee"], Some(PRIYA)),
        ("daniel.okafor@audit.demo", "Daniel Okafor", "دانيال أوكافور", &["auditor"], None),
    ];
    for (email, name, name_ar, roles, employee) in users {
        let roles: Vec<String> = roles.iter().map(|r| (*r).to_owned()).collect();
        sqlx::query!(
            "INSERT INTO users (id, email, name, name_ar, roles, employee_id, password_hash) VALUES ($1, $2, $3, $4, $5, $6, $7)",
            Uuid::now_v7(),
            email,
            name,
            name_ar,
            &roles,
            employee.map(|e| people[e].id),
            hash
        )
        .execute(db)
        .await?;
    }
    let hr = [caller(db, "aisha.rahman@qandeel.demo").await?, caller(db, "rohan.mehta@qandeel.demo").await?];
    let finance = [caller(db, "omar.haddad@qandeel.demo").await?, caller(db, "layla.mansour@qandeel.demo").await?];

    // Fourteen months, each through every step.
    let sets = {
        let mut conn = db.acquire().await?;
        payroll::rule_sets(&mut conn).await?
    };
    // Every year's main leave first, so that nobody carries years of leave never taken.
    let mut book = LeaveBook::new(payroll::in_force(&sets, plan.first)?.clone());
    book.story(&plan, &people);
    let yearly = book.yearly(db, &plan, &people, &hr, clock).await?;
    tracing::debug!(yearly, "yearly leave written");
    let history: Vec<Period> = plan.history().collect();
    for (n, month) in history.into_iter().enumerate() {
        inputs_of(db, &plan, &people, month, &mut dice, &mut book, &hr, clock).await?;
        let due = wps::due_date(&payroll::in_force(&sets, month)?.wps, month);
        history_run(db, &plan, month, due, &hr[n % 2], &finance[n % 2], clock).await?;
    }

    // The open month, with the cases that make payroll hard.
    open_month(db, &plan, &people, &mut book, &hr, clock).await?;
    runs::create(db, &hr[0], plan.open, today).await?;
    tracing::info!(seconds = started.elapsed().as_secs_f32(), people = people.len(), story_day = %today, "demo data ready");
    Ok(())
}

/// What happened in a month of the history: overtime on site, leave, a few bonuses, and the story's events.
#[allow(clippy::too_many_arguments)]
async fn inputs_of(
    db: &PgPool,
    plan: &Plan,
    people: &[Seed],
    month: Period,
    dice: &mut Dice,
    book: &mut LeaveBook,
    hr: &[Caller; 2],
    clock: Clock,
) -> anyhow::Result<()> {
    let holidays = plan.holidays_in(month);
    let off = plan.off();
    // Bilal Qureshi works on this holiday in the story (perhaps on a time sheet that comes in late): no leave over it.
    let (shift, _) = plan.bilal_holiday();
    if month == plan.open.prev() {
        // Ahmed Fahmy falls ill in the second half of last month; his sick leave goes on into this one.
        let [(from, to), _] = plan.ahmed_sick();
        insert_leave(db, &book.rules, &people[AHMED], LeaveKind::Sick, from, to, off, "Back injury, hospital report", hr, clock).await?;
    }
    for (i, p) in people.iter().enumerate() {
        if !p.employed(month.start()) && !p.employed(month.end()) {
            continue;
        }
        if p.site() && dice.chance(55) {
            // Overtime on site: a few evenings, sometimes a rest day, now and then a public holiday.
            for _ in 0..dice.range(2, 5) {
                let d = month.start() + Days::new(dice.below(u64::from(month.days())));
                if !p.employed(d) || !p.works_on(d) || off.contains(&d) {
                    continue;
                }
                let hours = Decimal::from(dice.range(1, 2)) + if dice.chance(30) { dec!(0.5) } else { Decimal::ZERO };
                let kind = if dice.chance(15) { "night_overtime" } else { "overtime" };
                // Nobody works while away on leave (checked after the dice, so that the rest of the story stays put).
                if book.away(p, d) {
                    continue;
                }
                insert_time(db, p.id, d, kind, hours, "Site overtime", clock).await?;
            }
            if dice.chance(20) {
                let d = month.start() + Days::new(dice.below(u64::from(month.days())));
                if p.employed(d) && !p.works_on(d) && !off.contains(&d) && !book.away(p, d) {
                    insert_time(db, p.id, d, "rest_day", dec!(8), "Shutdown work on the rest day", clock).await?;
                }
            }
            // Bilal Qureshi's holiday work is part of the story of the open month.
            if let Some(h) = holidays.first().copied()
                && p.employed(h)
                && dice.chance(25)
                && i != BILAL
                && !book.away(p, h)
            {
                insert_time(db, p.id, h, "public_holiday", dec!(8), "Emergency call-out on the public holiday", clock).await?;
            }
        }
        // Annual leave: more in summer and at the end of the year.
        let busy = matches!(month.month, 6..=8 | 12);
        if dice.chance(if busy { 14 } else { 5 }) && (month.start() - p.join).num_days() > 365 {
            let start = month.start() + Days::new(dice.below(10));
            let end = (start + Days::new(dice.range(4, if busy { 21 } else { 9 }) as u64)).min(month.end());
            // Only days already earned, and not on days the timesheet has the person at work.
            let days = crate::leave::count_days(&book.rules, LeaveKind::Annual, start, end, &p.rest_days(), off);
            if p.employed(start)
                && p.employed(end)
                && book.allows(p, start, days)
                && !(i == BILAL && start <= shift && shift <= end)
                && !worked(db, p.id, start, end).await?
            {
                let n = insert_leave(db, &book.rules, p, LeaveKind::Annual, start, end, off, "Annual leave", hr, clock).await?;
                book.take(p, n);
            }
        }
        if dice.chance(3) && i != AHMED {
            let start = month.start() + Days::new(dice.below(20));
            let end = (start + Days::new(dice.range(1, 3) as u64)).min(month.end());
            if p.employed(start)
                && p.employed(end)
                && !(i == BILAL && start <= shift && shift <= end)
                && !worked(db, p.id, start, end).await?
            {
                insert_leave(db, &book.rules, p, LeaveKind::Sick, start, end, off, "Flu, medical certificate attached", hr, clock).await?;
            }
        }
        // Year-end bonus in December.
        if month.month == 12 && p.job.2 >= 3 && p.employed(month.end()) {
            let en = format!("Year-end bonus {}", month.year);
            let ar = format!("مكافأة نهاية عام {}", month.year);
            insert_item(db, p.id, month, "bonus", &en, &ar, round_to(p.basic * dec!(0.5), 50), clock).await?;
        }
    }
    // A maternity leave in the history.
    let (m_from, m_to) = plan.maternity();
    if month.contains(m_from)
        && let Some(i) = mother(plan, people)
    {
        insert_leave(db, &book.rules, &people[i], LeaveKind::Maternity, m_from, m_to, off, "Maternity leave", hr, clock).await?;
    }
    // An advance in the history, recovered in four instalments.
    let (advance_month, granted) = plan.history_advance();
    if month == advance_month {
        sqlx::query!(
            "INSERT INTO advances (id, employee_id, principal, instalment, first_period, granted_on, note, created_at)
             VALUES ($1, $2, 4000, 1000, $3, $4, 'School fees', $5)",
            Uuid::now_v7(),
            people[BILAL].id,
            month.start(),
            granted,
            clock.past(at(granted, 13, 0))
        )
        .execute(db)
        .await?;
    }
    Ok(())
}

async fn insert_time(
    db: &PgPool,
    employee: Uuid,
    d: NaiveDate,
    kind: &str,
    hours: Decimal,
    note: &str,
    clock: Clock,
) -> anyhow::Result<()> {
    insert_time_at(db, employee, d, kind, hours, note, clock.past(at(d + Days::new(1), 8, 30))).await
}

async fn insert_time_at(
    db: &PgPool,
    employee: Uuid,
    d: NaiveDate,
    kind: &str,
    hours: Decimal,
    note: &str,
    created: DateTime<Utc>,
) -> anyhow::Result<()> {
    sqlx::query!(
        "INSERT INTO time_entries (id, employee_id, work_date, kind, hours, note, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT DO NOTHING",
        Uuid::now_v7(),
        employee,
        d,
        kind,
        hours,
        note,
        created
    )
    .execute(db)
    .await?;
    Ok(())
}

/// An approved leave, unless it would overlap another: the days it uses, or 0. Annual and other planned leave is
/// asked for a week ahead; sick leave is reported on its first day, with the certificate.
#[allow(clippy::too_many_arguments)]
async fn insert_leave(
    db: &PgPool,
    rules: &RuleSet,
    p: &Seed,
    kind: LeaveKind,
    from: NaiveDate,
    to: NaiveDate,
    holidays: &HashSet<NaiveDate>,
    reason: &str,
    hr: &[Caller; 2],
    clock: Clock,
) -> anyhow::Result<i32> {
    let days = crate::leave::count_days(rules, kind, from, to, &p.rest_days(), holidays);
    if days == 0 {
        return Ok(0);
    }
    let overlap = sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT 1 FROM leave_requests WHERE employee_id = $1 AND status IN ('pending', 'approved')
                            AND start_date <= $3 AND end_date >= $2) AS "e!""#,
        p.id,
        from,
        to
    )
    .fetch_one(db)
    .await?;
    if overlap {
        return Ok(0);
    }
    let (asked, decided) = if kind == LeaveKind::Sick {
        (at(from, 9, 5), at(from, 11, 20))
    } else {
        (at(from - Days::new(8), 9, 5), at(from - Days::new(4), 11, 20))
    };
    sqlx::query!(
        "INSERT INTO leave_requests (id, employee_id, kind, start_date, end_date, days, status, reason, decided_by, decided_at, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, 'approved', $7, $8, $9, $10)",
        Uuid::now_v7(),
        p.id,
        kind.code(),
        from,
        to,
        days,
        reason,
        hr[decider(hr, p)].id,
        clock.past(decided),
        clock.past(asked)
    )
    .execute(db)
    .await?;
    Ok(days)
}

#[allow(clippy::too_many_arguments)]
async fn insert_item(
    db: &PgPool,
    employee: Uuid,
    month: Period,
    category: &str,
    label: &str,
    label_ar: &str,
    amount: Decimal,
    clock: Clock,
) -> anyhow::Result<()> {
    sqlx::query!(
        "INSERT INTO pay_items (id, employee_id, category, label, label_ar, amount, start_period, recurring, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, false, $8)",
        Uuid::now_v7(),
        employee,
        category,
        label,
        label_ar,
        amount,
        first_day(month),
        clock.past(at(month.start() + Days::new(14), 10, 0))
    )
    .execute(db)
    .await?;
    Ok(())
}

/// The last banking day of a month: Monday to Friday, not a public holiday.
fn last_working_day(plan: &Plan, month: Period) -> NaiveDate {
    let mut d = month.end();
    while d.weekday().num_days_from_monday() >= 5 || plan.off().contains(&d) {
        d = d.pred_opt().unwrap_or(d);
    }
    d
}

/// One month of the history, through every step, with the times it would have happened.
#[allow(clippy::too_many_arguments)]
async fn history_run(
    db: &PgPool,
    plan: &Plan,
    month: Period,
    due: NaiveDate,
    maker: &Caller,
    checker: &Caller,
    clock: Clock,
) -> anyhow::Result<()> {
    let id = runs::create(db, maker, month, first_day(month)).await?;
    runs::calculate(db, maker, id).await?;
    let errors: Vec<String> = sqlx::query_scalar!(
        r#"SELECT code || ': ' || (message->>'en') AS "m!" FROM run_issues WHERE run_id = $1 AND severity = 'error'"#,
        id
    )
    .fetch_all(db)
    .await?;
    anyhow::ensure!(errors.is_empty(), "the demo history of {month} has errors: {errors:?}");
    let warnings = sqlx::query_scalar!("SELECT id FROM run_issues WHERE run_id = $1 AND severity = 'warning'", id).fetch_all(db).await?;
    if !warnings.is_empty() {
        runs::acknowledge_many(db, maker, id, &warnings, "Checked against the inputs of the month: expected.").await?;
    }
    let end = month.end();
    let calculated = clock.past(at(end - Days::new(6), 10, 40));
    sqlx::query!("UPDATE payslips SET created_at = $2 WHERE run_id = $1", id, calculated).execute(db).await?;
    sqlx::query!(
        "UPDATE run_issues SET acknowledged_at = $2 WHERE run_id = $1 AND acknowledged_at IS NOT NULL",
        id,
        clock.past(at(end - Days::new(5), 14, 10))
    )
    .execute(db)
    .await?;
    runs::submit(db, maker, id).await?;
    runs::approve(db, checker, id).await?;

    // Salaries go out on the last banking day. In one month the Abu Dhabi file went a day after the due date, and in
    // another the bank rejected one salary, which was paid again a few days later: the WPS report shows both.
    let value_date = last_working_day(plan, month);
    let created = (value_date - Days::new(1)).and_time(NaiveTime::from_hms_opt(10, 15, 0).unwrap_or_default());
    let files = wps::generate(db, checker, id, created).await?;
    let abu_dhabi = Uuid::from_u128(0xB2);
    for f in &files {
        let late = month == plan.late() && f.branch_id == abu_dhabi;
        let rejected: Vec<String> = if month == plan.bounced() && f.branch_id == abu_dhabi {
            sqlx::query_scalar!(
                "SELECT e.person_id FROM payslips p JOIN employees e ON e.id = p.employee_id
                  WHERE p.run_id = $1 AND e.branch_id = $2 AND p.net > 0 ORDER BY e.employee_no OFFSET 4 LIMIT 1",
                id,
                f.branch_id
            )
            .fetch_all(db)
            .await?
        } else {
            Vec::new()
        };
        let paid_on = if late { due + Days::new(1) } else { value_date };
        let answer = wps::simulate(db, checker, f.id, paid_on, &rejected).await?;
        wps::confirm(db, checker, f.id, &answer).await?;
        sqlx::query!(
            "UPDATE wps_files SET created_at = $2, confirmed_at = $3 WHERE id = $1",
            f.id,
            clock.past(at(created.date(), 10, 15)),
            clock.past(at(paid_on, 16, 45))
        )
        .execute(db)
        .await?;
    }
    let paid_on = runs::mark_paid(db, checker, id).await?;
    let mut last_paid = paid_on;
    if month == plan.bounced() {
        // HR corrected the bank account; finance sent the rejected salary again.
        let again = plan.working(value_date + Days::new(3), OFFICE_REST);
        let made = (again - Days::new(1)).and_time(NaiveTime::from_hms_opt(11, 30, 0).unwrap_or_default());
        for f in wps::repay(db, checker, id, made).await?.iter().filter(|f| f.purpose == "repayment") {
            let answer = wps::simulate(db, checker, f.id, again, &[]).await?;
            wps::confirm(db, checker, f.id, &answer).await?;
            sqlx::query!(
                "UPDATE wps_files SET created_at = $2, confirmed_at = $3 WHERE id = $1",
                f.id,
                clock.past(at(made.date(), 11, 30)),
                clock.past(at(again, 15, 20))
            )
            .execute(db)
            .await?;
        }
        last_paid = again;
    }
    let paid_at = clock.past(at(paid_on, 17, 0));
    sqlx::query!(
        "UPDATE payroll_runs SET created_at = $2, calculated_at = $3, submitted_at = $4, approved_at = $5, paid_at = $6 WHERE id = $1",
        id,
        clock.past(at(end - Days::new(9), 9, 12)),
        calculated,
        clock.past(at(end - Days::new(5), 15, 5)),
        clock.past(at(end - Days::new(4), 11, 30)),
        paid_at
    )
    .execute(db)
    .await?;
    let locked_at = clock.past(at(last_paid + Days::new(3), 12, 0)).max(paid_at);
    runs::lock_at(db, checker, id, locked_at, None).await?;
    Ok(())
}

/// The open month: a joiner, a leaver with final settlement, overtime on a public holiday, a sick leave that reaches
/// half pay, a salary advance, a back-dated promotion, bonuses, nationals with pension, and leave waiting for a
/// decision. Every fact lies before the day the story is written for.
async fn open_month(db: &PgPool, plan: &Plan, people: &[Seed], book: &mut LeaveBook, hr: &[Caller; 2], clock: Clock) -> anyhow::Result<()> {
    let month = plan.open;
    let off = plan.off();
    // The changes of the month are made by HR's first person.
    let maker = &hr[0];
    // Suresh Pillai resigned and leaves on the 18th after seven years: salary to the 18th, gratuity, leave.
    sqlx::query!("UPDATE employees SET last_day = $2, exit_reason = 'Resignation' WHERE id = $1", people[SURESH].id, plan.suresh_last())
        .execute(db)
        .await?;
    // Bilal Qureshi worked on a public holiday and some evenings; one shift goes beyond the daily limit of overtime.
    let bilal = people[BILAL].id;
    let (holiday, late) = plan.bilal_holiday();
    if late {
        // The timesheet of a holiday in a locked month came in late: it is paid now, as a correction.
        let entered = clock.past(at(month.start() + Days::new(1), 9, 0));
        let mut tx = db.begin().await?;
        sqlx::query!(
            "INSERT INTO time_entries (id, employee_id, work_date, kind, hours, note, created_at)
             VALUES ($1, $2, $3, 'public_holiday', 8, 'Chiller breakdown at Al Barsha tower (timesheet sent late)', $4)",
            Uuid::now_v7(),
            bilal,
            holiday,
            entered
        )
        .execute(&mut *tx)
        .await?;
        runs::touch(&mut tx, maker, bilal, holiday, holiday, "Late timesheet: work on a public holiday").await?;
        audit::record(
            &mut *tx,
            maker,
            "time.add",
            "employee",
            &bilal.to_string(),
            Some(bilal),
            json!({ "work_date": holiday, "kind": "public_holiday", "hours": "8", "late": true }),
        )
        .await?;
        tx.commit().await?;
    } else {
        insert_time(db, bilal, holiday, "public_holiday", dec!(8), "Chiller breakdown at Al Barsha tower", clock).await?;
    }
    for (d, kind, h, note) in plan.bilal_overtime() {
        insert_time(db, bilal, d, kind, hours(h), note, clock).await?;
    }
    // Ahmed Fahmy is still ill: his fifteen days at full pay ran out last month, so this month pays half.
    let [_, (from, to)] = plan.ahmed_sick();
    insert_leave(db, &book.rules, &people[AHMED], LeaveKind::Sick, from, to, off, "Back injury, continued", hr, clock).await?;
    // Paolo Reyes: a salary advance of 6,000 at 2,000 a month from this month. The cap on loan repayments (20% of
    // his 6,700) holds it to 1,340, and the rest waits: the payslip shows the cap at work.
    let granted = plan.advance_granted();
    sqlx::query!(
        "INSERT INTO advances (id, employee_id, principal, instalment, first_period, granted_on, note, created_at)
         VALUES ($1, $2, 6000, 2000, $3, $4, 'Family emergency', $5)",
        Uuid::now_v7(),
        people[PAOLO].id,
        month.start(),
        granted,
        clock.past(at(granted, 15, 0))
    )
    .execute(db)
    .await?;
    // Rahul Menon's promotion counts from the first of last month and was approved this month. Last month is locked,
    // so this month pays the difference for it as a correction.
    let rahul = people[RAHUL].id;
    let (effective, approved) = plan.promotion();
    let last =
        sqlx::query!("SELECT id, version FROM contracts WHERE employee_id = $1 ORDER BY version DESC LIMIT 1", rahul).fetch_one(db).await?;
    let note = format!("Promotion to Senior MEP Engineer, approved on {} {}", approved.day(), Period::of(approved).label().en);
    let mut tx = db.begin().await?;
    sqlx::query!("UPDATE contracts SET effective_to = $2 WHERE id = $1", last.id, effective.pred_opt()).execute(&mut *tx).await?;
    sqlx::query!(
        "INSERT INTO contracts (id, employee_id, version, effective_from, basic, housing, transport, other, rest_days, air_ticket_annual, note,
                                created_by, created_at)
         VALUES ($1, $2, $3, $4, 15500, 6200, 1000, 0, '{5,6}', 3200, $5, $6, $7)",
        Uuid::now_v7(),
        rahul,
        last.version + 1,
        effective,
        note,
        maker.id,
        clock.past(at(approved, 10, 0))
    )
    .execute(&mut *tx)
    .await?;
    runs::touch(&mut tx, maker, rahul, effective, day(9999, 12, 31), "Back-dated promotion").await?;
    audit::record(
        &mut *tx,
        maker,
        "contract.add",
        "employee",
        &rahul.to_string(),
        Some(rahul),
        json!({ "version": last.version + 1, "effective_from": effective, "note": "Promotion, back-dated" }),
    )
    .await?;
    tx.commit().await?;
    // Project completion bonuses, and a traffic fine recovered with the employee's written consent.
    for i in [SAEED, SHAMMA, JAMES] {
        insert_item(
            db,
            people[i].id,
            month,
            "bonus",
            "Project completion bonus: Marina towers",
            "مكافأة إنجاز مشروع: أبراج المارينا",
            dec!(5000),
            clock,
        )
        .await?;
    }
    let site: Vec<&Seed> = people.iter().skip(JAMES + 1).filter(|p| p.site() && p.employed(month.end())).take(16).collect();
    for (i, p) in site.iter().enumerate() {
        if let Some(d) = plan.site_overtime(i)
            && p.employed(d)
        {
            insert_time(db, p.id, d, "overtime", Decimal::from(1 + (i as i64 % 2)), "Site overtime", clock).await?;
        }
        if i % 3 == 0
            && let Some(h) = plan.past_holiday()
            && p.employed(h)
        {
            insert_time(db, p.id, h, "public_holiday", dec!(6), "Event support on the public holiday", clock).await?;
        }
    }
    if let Some(p) = site.get(3) {
        insert_item(db, p.id, month, "fine", "Traffic fine in a company vehicle", "مخالفة مرورية في سيارة الشركة", dec!(400), clock)
            .await?;
    }
    if let Some(p) = site.get(5) {
        for d in plan.absences() {
            if p.employed(d) {
                insert_time(db, p.id, d, "unpaid_absence", Decimal::ZERO, "Absent without leave", clock).await?;
            }
        }
    }
    // Leave waiting for Priya Nair, team lead, and her own request, waiting for HR. Both lie in the next month, so
    // nobody who leaves this month is among them.
    let settled = plan.open.plus(-11).start();
    let team: Vec<&Seed> = people
        .iter()
        .enumerate()
        .filter(|(i, p)| *i != SURESH && p.manager == Some(PRIYA) && p.last_day.is_none() && p.join < settled)
        .map(|(_, p)| p)
        .take(3)
        .collect();
    let made = plan.requests_made();
    for (i, p) in team.iter().enumerate() {
        let (from, to) = plan.team_leave(i);
        let days = crate::leave::count_days(&book.rules, LeaveKind::Annual, from, to, &p.rest_days(), off);
        sqlx::query!(
            "INSERT INTO leave_requests (id, employee_id, kind, start_date, end_date, days, status, reason, created_at)
             VALUES ($1, $2, 'annual', $3, $4, $5, 'pending', $6, $7)",
            Uuid::now_v7(),
            p.id,
            from,
            to,
            days,
            ["Family visit", "Wedding at home", "Home leave"][i % 3],
            clock.past(at(made, 9, 30 + i as u32 * 7))
        )
        .execute(db)
        .await?;
    }
    // The end of the month: three people of the office away, two requests waiting for HR, so the month's calendar
    // shows who is off. Only days already earned.
    let mother = mother(plan, people);
    let mut k = 0;
    for (i, p) in people.iter().enumerate().skip(JAMES + 1) {
        if k == 5 {
            break;
        }
        if p.site() || p.last_day.is_some() || p.manager == Some(PRIYA) || p.join >= settled || mother == Some(i) {
            continue;
        }
        let (from, to) = if k < 3 { plan.month_end_leave(k) } else { plan.month_end_request(k - 3) };
        let days = crate::leave::count_days(&book.rules, LeaveKind::Annual, from, to, &p.rest_days(), off);
        if !book.allows(p, from, days) {
            continue;
        }
        if k < 3 {
            let n = insert_leave(
                db,
                &book.rules,
                p,
                LeaveKind::Annual,
                from,
                to,
                off,
                ["Family visit", "Annual leave", "Trip home"][k],
                hr,
                clock,
            )
            .await?;
            if n == 0 {
                continue;
            }
            book.take(p, n);
        } else {
            sqlx::query!(
                "INSERT INTO leave_requests (id, employee_id, kind, start_date, end_date, days, status, reason, created_at)
                 VALUES ($1, $2, 'annual', $3, $4, $5, 'pending', $6, $7)",
                Uuid::now_v7(),
                p.id,
                from,
                to,
                days,
                ["Family wedding", "Annual leave"][k - 3],
                clock.past(at(made, 10, 15 + k as u32 * 5))
            )
            .execute(db)
            .await?;
        }
        k += 1;
    }
    let (from, to) = plan.own_leave();
    let days = crate::leave::count_days(&book.rules, LeaveKind::Annual, from, to, &people[PRIYA].rest_days(), off);
    sqlx::query!(
        "INSERT INTO leave_requests (id, employee_id, kind, start_date, end_date, days, status, reason, created_at)
         VALUES ($1, $2, 'annual', $3, $4, $5, 'pending', 'Family trip', $6)",
        Uuid::now_v7(),
        people[PRIYA].id,
        from,
        to,
        days,
        clock.past(at(made, 12, 0))
    )
    .execute(db)
    .await?;
    Ok(())
}
