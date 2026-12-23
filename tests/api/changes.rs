//! Changes that arrive late: after a month was calculated, approved or locked, and for people who came or went.
//! Every amount that is due is paid once, and what was paid too much is taken back once.

use crate::support::*;
use reqwest::{Method, StatusCode};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde_json::{Value, json};
use uuid::Uuid;

/// The payslip document of a run. None when the employee has none in it.
async fn slip(w: &World, run: Uuid, employee: Uuid) -> Option<Value> {
    sqlx::query_scalar("SELECT document FROM payslips WHERE run_id = $1 AND employee_id = $2")
        .bind(run)
        .bind(employee)
        .fetch_optional(&w.db)
        .await
        .unwrap()
}

fn total(slip: &Value, code: &str) -> Decimal {
    slip["lines"].as_array().unwrap().iter().filter(|l| l["code"] == code).map(|l| money(&l["amount"])).sum()
}

/// What the corrections of `month` add to the payslip, less what they take back.
fn corrected(slip: &Value, month: &str) -> Decimal {
    let lines = slip["lines"].as_array().unwrap().iter();
    lines
        .filter(|l| l["source_id"].as_str().is_some_and(|s| s.starts_with(&format!("{month}:"))))
        .map(|l| if l["section"] == "deduction" { -money(&l["amount"]) } else { money(&l["amount"]) })
        .sum()
}

async fn overtime(w: &World, hr: &Person, employee: Uuid, date: &str, hours: &str) -> Uuid {
    let entry = json!({ "date": date, "kind": "overtime", "hours": hours });
    let (status, body) = w.post(hr, &format!("/api/employees/{employee}/time"), entry).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    body["id"].as_str().unwrap().parse().unwrap()
}

async fn open_run(w: &World, hr: &Person, month: &str) -> Uuid {
    let (status, body) = w.post(hr, "/api/runs", json!({ "period": month })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    w.run_of(month).await
}

async fn open_corrections(w: &World, employee: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM corrections WHERE employee_id = $1 AND settled_run_id IS NULL AND closed_at IS NULL")
        .bind(employee)
        .fetch_one(&w.db)
        .await
        .unwrap()
}

/// Somebody with plain months: no time, no leave and no item since October, employed long before, and whose year of
/// service does not start again in these months.
async fn plain_employee(w: &World) -> Uuid {
    sqlx::query_scalar(
        "SELECT e.id FROM employees e
          WHERE e.last_day IS NULL AND e.join_date < '2025-06-01' AND extract(month FROM e.join_date) BETWEEN 2 AND 9
            AND NOT e.uae_national AND NOT EXISTS (SELECT 1 FROM users u WHERE u.employee_id = e.id)
            AND NOT EXISTS (SELECT 1 FROM time_entries t WHERE t.employee_id = e.id AND t.work_date >= '2026-10-01')
            AND NOT EXISTS (SELECT 1 FROM leave_requests l WHERE l.employee_id = e.id AND l.end_date >= '2026-10-01')
            AND NOT EXISTS (SELECT 1 FROM pay_items i WHERE i.employee_id = e.id AND i.start_period >= '2026-10-01')
            AND NOT EXISTS (SELECT 1 FROM advances a WHERE a.employee_id = e.id)
            AND NOT EXISTS (SELECT 1 FROM corrections c WHERE c.employee_id = e.id)
          ORDER BY e.employee_no LIMIT 1",
    )
    .fetch_one(&w.db)
    .await
    .unwrap()
}

#[tokio::test]
async fn overtime_that_came_late_is_paid_once_however_often_the_month_changes() {
    let w = World::demo().await;
    let (hr, finance) = (w.person(AISHA).await, w.person(OMAR).await);
    let someone = plain_employee(&w).await;
    // November is locked, and had no overtime for this person.
    overtime(&w, &hr, someone, "2026-11-10", "2").await;
    let december = w.run_of("2026-12").await;
    w.approve(&hr, &finance, december).await;
    let first = corrected(&slip(&w, december, someone).await.unwrap(), "2026-11");
    assert!(first > Decimal::ZERO);
    w.pay_and_lock(&finance, december).await;

    // Two more hours of November turn up in January: only they are still due.
    overtime(&w, &hr, someone, "2026-11-11", "2").await;
    let january = open_run(&w, &hr, "2027-01").await;
    w.prepare(&hr, january).await;
    assert_eq!(corrected(&slip(&w, january, someone).await.unwrap(), "2026-11"), first, "the second day, not the first one again");
    w.end().await;
}

#[tokio::test]
async fn a_change_after_the_run_was_calculated_waits_for_the_next_run() {
    let w = World::demo().await;
    let (hr, finance) = (w.person(AISHA).await, w.person(OMAR).await);
    let someone = plain_employee(&w).await;
    overtime(&w, &hr, someone, "2026-11-10", "2").await;
    let december = w.run_of("2026-12").await;
    w.approve(&hr, &finance, december).await;
    let first = corrected(&slip(&w, december, someone).await.unwrap(), "2026-11");
    // December is approved with the first change; the second one of the same month comes now.
    overtime(&w, &hr, someone, "2026-11-11", "2").await;
    w.pay_and_lock(&finance, december).await;
    assert_eq!(open_corrections(&w, someone).await, 1, "the second change is not settled by a run that did not know it");
    let january = open_run(&w, &hr, "2027-01").await;
    w.approve(&hr, &finance, january).await;
    assert_eq!(corrected(&slip(&w, january, someone).await.unwrap(), "2026-11"), first);
    w.pay_and_lock(&finance, january).await;
    assert_eq!(open_corrections(&w, someone).await, 0);
    w.end().await;
}

#[tokio::test]
async fn what_the_cap_held_back_is_taken_in_the_months_after() {
    let w = World::demo().await;
    let (hr, finance) = (w.person(AISHA).await, w.person(OMAR).await);
    let someone = plain_employee(&w).await;
    let fine = json!({ "category": "damage", "label": "Broken tools", "amount": "9000", "start_period": "2026-12" });
    let (status, body) = w.post(&hr, &format!("/api/employees/{someone}/items"), fine).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let december = w.run_of("2026-12").await;
    w.approve(&hr, &finance, december).await;
    let first = total(&slip(&w, december, someone).await.unwrap(), "damage");
    assert!(first > Decimal::ZERO && first < dec!(9000), "capped: {first}");
    w.pay_and_lock(&finance, december).await;
    let january = open_run(&w, &hr, "2027-01").await;
    w.prepare(&hr, january).await;
    let second = total(&slip(&w, january, someone).await.unwrap(), "damage");
    assert_eq!(second, first.min(dec!(9000) - first), "the rest, up to the same cap");
    w.end().await;
}

#[tokio::test]
async fn an_overpayment_beyond_the_cap_keeps_its_correction_open() {
    let w = World::demo().await;
    let (hr, finance) = (w.person(AISHA).await, w.person(OMAR).await);
    let someone = plain_employee(&w).await;
    // Twenty-five days of November were unpaid leave, known only now.
    sqlx::query(
        "INSERT INTO leave_requests (id, employee_id, kind, start_date, end_date, days, status, reason) VALUES ($1, $2, 'unpaid', '2026-11-02', '2026-11-26', 25, 'pending', 'Family matters')",
    )
    .bind(Uuid::now_v7())
    .bind(someone)
    .execute(&w.db)
    .await
    .unwrap();
    let request: Uuid =
        sqlx::query_scalar("SELECT id FROM leave_requests WHERE employee_id = $1 AND kind = 'unpaid' AND start_date = '2026-11-02'")
            .bind(someone)
            .fetch_one(&w.db)
            .await
            .unwrap();
    let (status, body) = w.post(&hr, &format!("/api/leave/{request}/decision"), json!({ "approve": true })).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

    let mut taken = Decimal::ZERO;
    let mut run = w.run_of("2026-12").await;
    for next in ["2027-01", "2027-02"] {
        w.approve(&hr, &finance, run).await;
        let part = -corrected(&slip(&w, run, someone).await.unwrap(), "2026-11");
        assert!(part > Decimal::ZERO, "each month takes a part until all is back");
        taken += part;
        w.pay_and_lock(&finance, run).await;
        assert_eq!(open_corrections(&w, someone).await, 1);
        run = open_run(&w, &hr, next).await;
    }
    // Together never more than the pay of the twenty-five days.
    let (gross,): (Decimal,) = sqlx::query_as(
        "SELECT basic + housing + transport + other FROM contracts WHERE employee_id = $1 ORDER BY effective_from DESC LIMIT 1",
    )
    .bind(someone)
    .fetch_one(&w.db)
    .await
    .unwrap();
    assert!(taken < gross * dec!(25) / dec!(30) + Decimal::ONE, "{taken} of {gross}");
    w.end().await;
}

async fn newcomer(w: &World, joined: &str) -> Value {
    let branch: Uuid = sqlx::query_scalar("SELECT id FROM branches WHERE code = 'DXB'").fetch_one(&w.db).await.unwrap();
    let department: Uuid = sqlx::query_scalar("SELECT id FROM departments WHERE code = 'FM'").fetch_one(&w.db).await.unwrap();
    json!({
        "name": "Lalitha Venkat", "name_ar": "لاليثا فينكات", "email": "lalitha.venkat@qandeel.demo", "phone": "+971505550199",
        "nationality": "IN", "gender": "female", "birth_date": "1994-07-21", "branch_id": branch, "department_id": department,
        "manager_id": null, "job_title": "Site Coordinator", "job_title_ar": "منسقة موقع", "person_id": "10987654321098",
        "labour_card_no": "998877665", "emirates_id": ratib_engine::ids::emirates_id(1994, 7_654_321), "join_date": joined,
        "contract": { "effective_from": joined, "basic": "3000", "housing": "1200", "transport": "300", "other": "0" },
        "bank": { "bank_name": "Mangrove Bank", "iban": ratib_engine::ids::iban_ae("061", "0000000098765432").unwrap(), "routing_code": "806110103" }
    })
}

#[tokio::test]
async fn somebody_entered_after_their_first_month_was_locked_is_paid_for_it() {
    let w = World::demo().await;
    let hr = w.person(AISHA).await;
    let (status, body) = w.post(&hr, "/api/employees", newcomer(&w, "2026-11-16").await).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let id: Uuid = body["id"].as_str().unwrap().parse().unwrap();
    let december = w.run_of("2026-12").await;
    w.prepare(&hr, december).await;
    let slip = slip(&w, december, id).await.unwrap();
    // 4,500 a month: all of December, and 15 days of the 30 of November.
    assert_eq!(money(&slip["net"]), dec!(6750), "{}", slip["lines"]);
    assert_eq!(corrected(&slip, "2026-11"), dec!(2250));
    w.end().await;
}

#[tokio::test]
async fn a_national_needs_a_known_pension_scheme() {
    let w = World::demo().await;
    let hr = w.person(AISHA).await;
    let mut national = newcomer(&w, "2026-12-20").await;
    national["nationality"] = json!("AE");
    for scheme in [Value::Null, json!("gpssa")] {
        national["pension_scheme"] = scheme;
        let (status, body) = w.post(&hr, "/api/employees", national.clone()).await;
        assert_eq!((status, body["field"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("pension_scheme")), "{body}");
    }
    national["pension_scheme"] = json!("gpssa_2023");
    let (status, body) = w.post(&hr, "/api/employees", national).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    w.end().await;
}

#[tokio::test]
async fn somebody_who_left_in_a_locked_month_gets_the_settlement_with_the_next_run() {
    let w = World::demo().await;
    let (hr, finance) = (w.person(AISHA).await, w.person(OMAR).await);
    let someone = plain_employee(&w).await;
    let exit = format!("/api/employees/{someone}/exit");
    // HR hears in December that the last day was 20 November; November was paid in full.
    let (status, body) = w.post(&hr, &exit, json!({ "last_day": "2026-11-20", "reason": "Resignation" })).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (_, estimate) = w.post(&hr, "/api/eos/estimate", json!({ "employee_id": someone, "last_day": "2026-11-20" })).await;
    let gratuity = money(&estimate["settlement"]["gratuity"]);
    assert!(gratuity > Decimal::ZERO, "{estimate}");
    let (_, open) = w.get(&hr, "/api/corrections").await;
    let mine = open.as_array().unwrap().iter().find(|c| c["employee_id"] == json!(someone)).unwrap();
    assert_eq!(mine["payable"], true, "{mine}");

    let december = w.run_of("2026-12").await;
    w.approve(&hr, &finance, december).await;
    let paid = slip(&w, december, someone).await.expect("a payslip for the settlement");
    assert_eq!(total(&paid, "basic"), Decimal::ZERO, "no salary for December");
    assert_eq!(total(&paid, "retro_gratuity"), gratuity);
    // Ten days of November were paid too much, and come back out of the settlement.
    let (basic, gross): (Decimal, Decimal) = sqlx::query_as(
        "SELECT basic, basic + housing + transport + other FROM contracts WHERE employee_id = $1 ORDER BY effective_from DESC LIMIT 1",
    )
    .bind(someone)
    .fetch_one(&w.db)
    .await
    .unwrap();
    let too_much = gross / dec!(3);
    let off = (total(&paid, "overpayment") - too_much).abs();
    assert!(off <= dec!(0.03), "a third of {gross}: {}", total(&paid, "overpayment"));
    let days = money(&estimate["leave_balance_days"]);
    let leave = (days * basic / dec!(30)).round_dp(2);
    assert!((total(&paid, "retro_leave_encashment") - leave).abs() <= dec!(0.01), "{days} days: {}", paid["lines"]);

    // The journal takes the settlement out of the provisions and the overpaid salary out of the cost of salaries.
    let (_, journal) = w.get(&hr, "/api/reports/journal?period=2026-12").await;
    let account = |code: &str| journal["lines"].as_array().unwrap().iter().any(|l| l["account"] == code);
    assert!(account("2310") && !account("1320"), "{journal}");
    assert_eq!(journal["debits"], journal["credits"]);

    // The salary file is valid with them in it, and locking settles the correction.
    w.pay_and_lock(&finance, december).await;
    assert_eq!(open_corrections(&w, someone).await, 0);
    let january = open_run(&w, &hr, "2027-01").await;
    w.prepare(&hr, january).await;
    assert!(slip(&w, january, someone).await.is_none(), "nothing is left to pay");
    w.end().await;
}

#[tokio::test]
async fn a_last_day_moves_and_can_be_taken_back() {
    let w = World::demo().await;
    let (hr, finance) = (w.person(AISHA).await, w.person(OMAR).await);
    let suresh = w.employee("Suresh Pillai").await;
    let exit = format!("/api/employees/{suresh}/exit");
    let december = w.run_of("2026-12").await;
    w.approve(&hr, &finance, december).await;
    let settled = slip(&w, december, suresh).await.unwrap();
    assert!(total(&settled, "gratuity") > Decimal::ZERO);
    // While the month is approved the settlement stands: moving the day would change an approved payslip.
    let later = json!({ "last_day": "2027-01-15", "reason": "Handover" });
    let (status, body) = w.post(&hr, &exit, later.clone()).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("run_approved")), "{body}");
    w.pay_and_lock(&finance, december).await;
    // Once it is locked, the next run pays the rest of December and takes the settlement of December back.
    let (status, body) = w.post(&hr, &exit, later).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let january = open_run(&w, &hr, "2027-01").await;
    w.prepare(&hr, january).await;
    let slip_now = slip(&w, january, suresh).await.unwrap();
    assert!(total(&slip_now, "gratuity") > total(&settled, "gratuity"), "four more weeks of service");
    assert!(total(&slip_now, "retro_basic") > Decimal::ZERO, "19 to 31 December");
    assert!(corrected(&slip_now, "2026-12") < Decimal::ZERO, "{}", slip_now["lines"]);

    // He stays after all.
    let (status, body) = w.call(Some(&hr), Method::DELETE, &exit, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = w.call(Some(&hr), Method::DELETE, &exit, None).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("not_leaving")));
    w.prepare(&hr, january).await;
    let stays = slip(&w, january, suresh).await.unwrap();
    assert_eq!(total(&stays, "gratuity"), Decimal::ZERO);
    assert_eq!(stays["days"]["employed"], 31);
    w.end().await;
}

#[tokio::test]
async fn a_salary_that_bounced_goes_to_the_new_account() {
    let w = World::demo().await;
    let (hr, finance) = (w.person(AISHA).await, w.person(OMAR).await);
    let run = w.run_of("2026-12").await;
    w.approve(&hr, &finance, run).await;
    let (_, files) = w.post(&finance, &format!("/api/runs/{run}/wps"), json!({})).await;
    let bilal = w.employee("Bilal Qureshi").await;
    let person: String = sqlx::query_scalar("SELECT person_id FROM employees WHERE id = $1").bind(bilal).fetch_one(&w.db).await.unwrap();
    for f in files.as_array().unwrap() {
        let id = f["id"].as_str().unwrap();
        let ask = json!({ "value_date": "2026-12-30", "rejected": [&person] });
        let (status, answer) = w.post(&finance, &format!("/api/wps/{id}/simulate"), ask).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let (status, body) = w.post(&finance, &format!("/api/wps/{id}/confirmation"), json!({ "content": answer["content"] })).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let (status, _) = w.post(&finance, &format!("/api/runs/{run}/paid"), json!({})).await;
    assert_eq!(status, StatusCode::OK);

    let iban = ratib_engine::ids::iban_ae("061", "0000000055554444").unwrap();
    let account = json!({ "bank_name": "Mangrove Bank", "iban": iban, "routing_code": "806110103" });
    let path = format!("/api/employees/{bilal}/bank");
    let (status, _) = w.call(Some(&finance), Method::PUT, &path, Some(account.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "only HR");
    let mut wrong = account.clone();
    wrong["iban"] = json!("AE080331234567890123456");
    let (status, body) = w.call(Some(&hr), Method::PUT, &path, Some(wrong)).await;
    assert_eq!((status, body["field"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("iban")));
    let (status, body) = w.call(Some(&hr), Method::PUT, &path, Some(account)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

    let (status, files) = w.post(&finance, &format!("/api/runs/{run}/wps/repay"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{files}");
    let again: String = sqlx::query_scalar("SELECT content FROM wps_files WHERE run_id = $1 AND current AND purpose = 'repayment'")
        .bind(run)
        .fetch_one(&w.db)
        .await
        .unwrap();
    assert!(again.contains(&iban) && again.contains(&person), "{again}");
    let logged: String =
        sqlx::query_scalar("SELECT details::text FROM audit_log WHERE action = 'bank.change'").fetch_one(&w.db).await.unwrap();
    assert!(!logged.contains(&iban), "the log names the account without showing it whole: {logged}");
    w.end().await;
}

#[tokio::test]
async fn wrong_entries_can_be_removed_until_a_month_has_paid_them() {
    let w = World::demo().await;
    let (hr, finance) = (w.person(AISHA).await, w.person(OMAR).await);
    let someone = plain_employee(&w).await;
    let base = format!("/api/employees/{someone}");
    let december = w.run_of("2026-12").await;
    w.prepare(&hr, december).await;
    let clean = money(&slip(&w, december, someone).await.unwrap()["net"]);

    let time = overtime(&w, &hr, someone, "2026-12-09", "2").await;
    let add = |path: &str, body: Value| {
        let (w, hr, path) = (&w, &hr, format!("{base}/{path}"));
        async move {
            let (status, made) = w.post(hr, &path, body).await;
            assert_eq!(status, StatusCode::CREATED, "{made}");
            made["id"].as_str().unwrap().to_owned()
        }
    };
    let bonus = |amount: &str| json!({ "category": "bonus", "label": "Bonus", "amount": amount, "start_period": "2026-12" });
    let item = add("items", bonus("750")).await;
    let allowance = json!({ "category": "allowance", "label": "Phone", "amount": "100", "start_period": "2026-12", "recurring": true });
    let recurring = add("items", allowance).await;
    let advance = json!({ "principal": "900", "instalment": "300", "first_period": "2026-12", "granted_on": "2026-12-05" });
    let advance = add("advances", advance).await;
    for path in [format!("time/{time}"), format!("items/{item}"), format!("advances/{advance}")] {
        let (status, body) = w.call(Some(&finance), Method::DELETE, &format!("{base}/{path}"), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "only HR: {body}");
        let (status, body) = w.call(Some(&hr), Method::DELETE, &format!("{base}/{path}"), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{path}: {body}");
        let (status, _) = w.call(Some(&hr), Method::DELETE, &format!("{base}/{path}"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }
    let kept = add("items", bonus("200")).await;
    w.approve(&hr, &finance, december).await;
    assert_eq!(money(&slip(&w, december, someone).await.unwrap()["net"]), clean + dec!(300));

    // Paid by an approved month: a one-off item stays, a recurring one ends.
    let (status, body) = w.call(Some(&hr), Method::DELETE, &format!("{base}/items/{kept}"), None).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("paid_already")));
    let (status, body) = w.call(Some(&hr), Method::DELETE, &format!("{base}/items/{recurring}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    w.pay_and_lock(&finance, december).await;
    let january = open_run(&w, &hr, "2027-01").await;
    w.prepare(&hr, january).await;
    assert_eq!(money(&slip(&w, january, someone).await.unwrap()["net"]), clean);
    w.end().await;
}

#[tokio::test]
async fn two_people_open_the_same_month_once() {
    let w = World::demo().await;
    let (aisha, rohan, finance) = (w.person(AISHA).await, w.person(ROHAN).await, w.person(OMAR).await);
    let december = w.run_of("2026-12").await;
    w.approve(&aisha, &finance, december).await;
    w.pay_and_lock(&finance, december).await;
    let month = json!({ "period": "2027-01" });
    let (a, b) = tokio::join!(w.post(&aisha, "/api/runs", month.clone()), w.post(&rohan, "/api/runs", month.clone()));
    let mut statuses = vec![a.0, b.0];
    statuses.sort();
    assert_eq!(statuses, vec![StatusCode::CREATED, StatusCode::CONFLICT], "{} {}", a.1, b.1);
    w.end().await;
}

/// Whichever comes first, nobody approves amounts that were calculated behind their back.
#[tokio::test]
async fn a_change_and_an_approval_at_the_same_moment_never_both_count() {
    let w = World::demo().await;
    let (hr, rohan, finance) = (w.person(AISHA).await, w.person(ROHAN).await, w.person(OMAR).await);
    let run = w.run_of("2026-12").await;
    w.prepare(&hr, run).await;
    w.post(&hr, &format!("/api/runs/{run}/submit"), json!({})).await;
    let bilal = w.employee("Bilal Qureshi").await;
    let time = json!({ "date": "2026-12-21", "kind": "overtime", "hours": "1" });
    let (approve, time_path) = (format!("/api/runs/{run}/approve"), format!("/api/employees/{bilal}/time"));
    let (approved, changed) = tokio::join!(w.post(&finance, &approve, json!({})), w.post(&rohan, &time_path, time));
    let ok = |s: StatusCode| s.is_success();
    assert!(ok(approved.0) != ok(changed.0), "{} {} / {} {}", approved.0, approved.1, changed.0, changed.1);
    w.end().await;
}

/// The pay of a sick day depends on the sick days before it: when an earlier leave turns out not to have been one, the
/// later months change too.
#[tokio::test]
async fn withdrawing_a_sick_leave_changes_the_later_sick_days_of_the_year() {
    let w = World::demo().await;
    let (hr, finance) = (w.person(AISHA).await, w.person(OMAR).await);
    let someone = plain_employee(&w).await;
    let number: String =
        sqlx::query_scalar("SELECT employee_no FROM employees WHERE id = $1").bind(someone).fetch_one(&w.db).await.unwrap();
    let me = w.user("somebody.sick@qandeel.demo", &["employee"], Some(&number)).await;
    let (_, before) = w.get(&me, "/api/me/leave/balance?as_of=2026-12-22").await;
    let used = before["sick_used"].as_i64().unwrap();
    let mut leaves = Vec::new();
    for (from, to) in [("2026-10-05", "2026-10-19"), ("2026-11-09", "2026-11-18")] {
        let (status, made) = w.post(&me, "/api/me/leave", json!({ "kind": "sick", "start_date": from, "end_date": to })).await;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        let id = made["id"].as_str().unwrap().to_owned();
        let (status, body) = w.post(&hr, &format!("/api/leave/{id}/decision"), json!({ "approve": true })).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        leaves.push(id);
    }
    let (_, balance) = w.get(&me, "/api/me/leave/balance?as_of=2026-12-22").await;
    assert_eq!(balance["sick_used"].as_i64().unwrap(), used + 25);
    assert_eq!((balance["sick_full_pay_left"].as_i64(), used), (Some(0), 0), "nobody else's days: {balance}");
    assert_eq!(balance["sick_half_pay_left"], 20);

    let december = w.run_of("2026-12").await;
    w.approve(&hr, &finance, december).await;
    let half = corrected(&slip(&w, december, someone).await.unwrap(), "2026-11");
    assert!(half < Decimal::ZERO, "days 16 to 25 are at half pay");
    w.pay_and_lock(&finance, december).await;
    // October was not a sick leave after all, so the ten days of November are the first of the year, at full pay.
    let (status, body) = w.post(&hr, &format!("/api/leave/{}/withdraw", leaves[0]), json!({ "note": "Entered for somebody else" })).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let january = open_run(&w, &hr, "2027-01").await;
    w.prepare(&hr, january).await;
    assert_eq!(corrected(&slip(&w, january, someone).await.unwrap(), "2026-11"), -half);
    w.end().await;
}
