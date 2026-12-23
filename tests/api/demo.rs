//! The demo keeps its story current: written for today, written again when it no longer reaches yesterday, closed to
//! requests while it is written, and never emptying a database that it did not write.

use crate::support::*;
use chrono::{Datelike, NaiveDate};
use ratib_api::{
    app::Server,
    auth, company,
    config::{Config, FirstUser},
    demo::fresh::{self, Reason, Verdict},
    documents::{Kind, Lang, letter_data},
    leave, runs, users,
};
use reqwest::{Method, StatusCode};
use rust_decimal::Decimal;
use tokio::net::TcpListener;
use uuid::Uuid;

fn d(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).unwrap()
}

#[tokio::test]
async fn while_the_demo_is_written_again_the_api_says_so() {
    let w = World::demo().await;
    let hr = w.person(AISHA).await;
    let gate = w.servers[0].state.gate.clone();
    let closed = gate.close().await;
    let response = w.http.get(w.url("/api/runs")).bearer_auth(&hr.token).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(response.headers().get("retry-after").is_some());
    let (_, body) = read(response).await;
    assert_eq!(body["code"], "demo_rebuilding");
    let (status, health) = w.call(None, Method::GET, "/api/health", None).await;
    assert_eq!((status, health["status"].as_str()), (StatusCode::OK, Some("rebuilding")));
    drop(closed);
    gate.open();
    let (status, _) = w.get(&hr, "/api/runs").await;
    assert_eq!(status, StatusCode::OK);
    w.end().await;
}

#[tokio::test]
async fn the_story_is_current_for_its_own_day_only() {
    let w = World::demo().await;
    assert_eq!(fresh::read(&w.db, d(2026, 12, 22)).await.unwrap(), Verdict::Current);
    assert_eq!(fresh::read(&w.db, d(2026, 12, 23)).await.unwrap(), Verdict::Rebuild(Reason::OtherDay));
    assert_eq!(fresh::read(&w.db, d(2027, 1, 1)).await.unwrap(), Verdict::Rebuild(Reason::NewMonth));
    sqlx::query("UPDATE demo_state SET finished_at = NULL").execute(&w.db).await.unwrap();
    assert_eq!(fresh::read(&w.db, d(2026, 12, 22)).await.unwrap(), Verdict::Rebuild(Reason::HalfMade));
    w.end().await;
}

/// Writes the story again for `day` and checks it as a visitor would find it: fourteen locked months, the open month
/// in draft, and the open month calculating without errors.
async fn rebuilt_for(day: NaiveDate) {
    let w = World::demo().await;
    fresh::rebuild(&w.db, day).await.expect("the demo is written again");
    let (story_day, finished): (NaiveDate, bool) =
        sqlx::query_as("SELECT story_day, finished_at IS NOT NULL FROM demo_state").fetch_one(&w.db).await.unwrap();
    assert_eq!((story_day, finished), (day, true));
    let runs_by_status: Vec<(String, i64)> =
        sqlx::query_as("SELECT status, count(*) FROM payroll_runs GROUP BY status ORDER BY status").fetch_all(&w.db).await.unwrap();
    assert_eq!(runs_by_status, vec![("draft".to_owned(), 1), ("locked".to_owned(), 14)], "{day}");
    let open: NaiveDate = sqlx::query_scalar("SELECT period FROM payroll_runs WHERE status = 'draft'").fetch_one(&w.db).await.unwrap();
    assert_eq!(open, NaiveDate::from_ymd_opt(day.year(), day.month(), 1).unwrap(), "{day}");
    // Nothing of the story is dated after the day it was written for.
    let late: i64 = sqlx::query_scalar("SELECT count(*) FROM time_entries WHERE work_date >= $1").bind(day).fetch_one(&w.db).await.unwrap();
    assert_eq!(late, 0, "{day}: time entries in the future");
    // Nobody is on a time sheet while on leave.
    let away: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM time_entries t JOIN leave_requests l ON l.employee_id = t.employee_id AND l.status = 'approved'
                                          AND t.work_date BETWEEN l.start_date AND l.end_date",
    )
    .fetch_one(&w.db)
    .await
    .unwrap();
    assert_eq!(away, 0, "{day}: time entries on days of leave");
    // Nobody decided on their own leave (the API does not let them), and every decision has a decider from the first
    // month in Ratib on.
    let own: i64 =
        sqlx::query_scalar("SELECT count(*) FROM leave_requests l JOIN users u ON u.id = l.decided_by WHERE u.employee_id = l.employee_id")
            .fetch_one(&w.db)
            .await
            .unwrap();
    assert_eq!(own, 0, "{day}: leave decided by the employee themselves");
    let first: NaiveDate = sqlx::query_scalar("SELECT min(period) FROM payroll_runs").fetch_one(&w.db).await.unwrap();
    let undecided: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM leave_requests WHERE status IN ('approved', 'rejected') AND decided_by IS NULL AND start_date >= $1",
    )
    .bind(first)
    .fetch_one(&w.db)
    .await
    .unwrap();
    assert_eq!(undecided, 0, "{day}: decisions in Ratib without a decider");
    nobody_took_more_leave_than_earned(&w, day).await;
    // The open month calculates without errors.
    let hr: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE email = $1").bind(AISHA).fetch_one(&w.db).await.unwrap();
    let mut conn = w.db.acquire().await.unwrap();
    let caller = auth::caller_by_id(&mut conn, hr).await.unwrap();
    drop(conn);
    let run: Uuid = sqlx::query_scalar("SELECT id FROM payroll_runs WHERE status = 'draft'").fetch_one(&w.db).await.unwrap();
    runs::calculate(&w.db, &caller, run).await.unwrap();
    let errors: Vec<String> = sqlx::query_scalar("SELECT code FROM run_issues WHERE run_id = $1 AND severity = 'error'")
        .bind(run)
        .fetch_all(&w.db)
        .await
        .unwrap();
    assert!(errors.is_empty(), "{day}: {errors:?}");
    // The joiner, the leaver, the sick leave at half pay and the holiday work are in it.
    let codes: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT l.code FROM payslip_lines l JOIN payslips p ON p.id = l.payslip_id WHERE p.run_id = $1")
            .bind(run)
            .fetch_all(&w.db)
            .await
            .unwrap();
    for code in ["gratuity", "sick_half_pay", "advance", "pension_employee"] {
        assert!(codes.iter().any(|c| c == code), "{day}: no {code} line in {codes:?}");
    }
    assert!(codes.iter().any(|c| c == "public_holiday_work" || c == "retro_public_holiday_work"), "{day}: {codes:?}");
    assert!(codes.iter().any(|c| c.starts_with("retro_")), "{day}: the back-dated promotion");
    every_payslip_adds_up(&w, day).await;
    w.end().await;
}

/// Annual leave is counted in calendar days and never goes beyond what was earned, also when HR approves every request
/// that waits.
async fn nobody_took_more_leave_than_earned(w: &World, day: NaiveDate) {
    let miscounted: i64 =
        sqlx::query_scalar("SELECT count(*) FROM leave_requests WHERE kind = 'annual' AND days <> end_date - start_date + 1")
            .fetch_one(&w.db)
            .await
            .unwrap();
    assert_eq!(miscounted, 0, "{day}: annual leave not counted in calendar days");
    let people: Vec<(Uuid, String)> = sqlx::query_as("SELECT id, employee_no FROM employees WHERE join_date <= $1 AND last_day IS NULL")
        .bind(day)
        .fetch_all(&w.db)
        .await
        .unwrap();
    let mut conn = w.db.acquire().await.unwrap();
    let mut left = Vec::new();
    for (id, no) in people {
        let b = leave::balance(&mut conn, id, day).await.unwrap();
        assert!(b.annual_balance >= b.annual_pending, "{day}: {no} has {} days and asks for {}", b.annual_balance, b.annual_pending);
        left.push(b.annual_balance);
    }
    let highest = left.iter().max().copied().unwrap_or_default();
    assert!(highest <= Decimal::from(60), "{day}: a balance of {highest} days");
    let average = left.iter().sum::<Decimal>() / Decimal::from(left.len());
    println!("{day}: {} balances from {:?} to {highest}, {average:.1} on average", left.len(), left.iter().min());
}

/// Gross, deductions and net of every payslip and the total of every run are the sums of the lines, and nobody owes the
/// company at the end of a month.
async fn every_payslip_adds_up(w: &World, day: NaiveDate) {
    let wrong: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM payslips p
         WHERE p.net < 0
            OR p.gross <> (SELECT coalesce(sum(amount), 0) FROM payslip_lines WHERE payslip_id = p.id AND section = 'earning')
            OR p.deductions <> (SELECT coalesce(sum(amount), 0) FROM payslip_lines WHERE payslip_id = p.id AND section = 'deduction')",
    )
    .fetch_one(&w.db)
    .await
    .unwrap();
    assert_eq!(wrong, 0, "{day}: payslips that do not add up");
    let runs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM payroll_runs r WHERE r.net <> (SELECT coalesce(sum(net), 0) FROM payslips WHERE run_id = r.id)",
    )
    .fetch_one(&w.db)
    .await
    .unwrap();
    assert_eq!(runs, 0, "{day}: runs whose total is not the sum of their payslips");
}

#[tokio::test]
async fn the_story_holds_on_new_years_day() {
    rebuilt_for(d(2027, 1, 1)).await;
}

#[tokio::test]
async fn the_story_holds_at_the_end_of_ramadan() {
    rebuilt_for(d(2027, 3, 10)).await;
}

#[tokio::test]
async fn the_story_holds_on_a_leap_day_with_forecast_holidays() {
    rebuilt_for(d(2028, 2, 29)).await;
}

#[tokio::test]
async fn the_story_holds_on_the_last_day_of_a_month() {
    rebuilt_for(d(2027, 6, 30)).await;
}

#[tokio::test]
async fn a_database_that_the_demo_did_not_write_is_never_emptied() {
    let (pool, name) = empty_database().await;
    sqlx::query("INSERT INTO company (name, name_ar, trade_licence, address, address_ar) VALUES ('Real Co', 'شركة', 'X', 'Dubai', 'دبي')")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(fresh::read(&pool, d(2026, 12, 22)).await.unwrap(), Verdict::NotDemo);
    assert!(fresh::rebuild(&pool, d(2026, 12, 22)).await.is_err());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = Server::start(Config::for_tests(), pool.clone(), listener).await.unwrap();
    assert!(!server.state.gate.is_closed(), "a real database is served as it is");
    server.stop().await;
    let companies: i64 = sqlx::query_scalar("SELECT count(*) FROM company").fetch_one(&pool).await.unwrap();
    assert_eq!(companies, 1);
    drop_database(pool, &name).await;
}

#[tokio::test]
async fn without_the_demo_the_first_account_comes_from_the_environment() {
    let (pool, name) = empty_database().await;
    let first = FirstUser {
        email: "owner@example.com".into(),
        name: "Owner".into(),
        password: "a long first password".into(),
        roles: vec!["hr".into(), "finance".into()],
    };
    let config = Config { demo: false, first_user: Some(first.clone()), ..Config::for_tests() };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = Server::start(config.clone(), pool.clone(), listener).await.unwrap();
    let address = server.address;
    let response = client()
        .post(format!("http://{address}/api/auth/login"))
        .json(&serde_json::json!({ "email": "owner@example.com", "password": "a long first password" }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    server.stop().await;
    // Only while there is no account: a second start with other values changes nothing.
    let other = FirstUser { email: "someone@example.com".into(), ..first };
    users::first_user(&pool, Some(&other)).await.unwrap();
    let accounts: Vec<String> = sqlx::query_scalar("SELECT email FROM users").fetch_all(&pool).await.unwrap();
    assert_eq!(accounts, vec!["owner@example.com".to_owned()]);
    let demo: i64 = sqlx::query_scalar("SELECT count(*) FROM company").fetch_one(&pool).await.unwrap();
    assert_eq!(demo, 0, "no demo data without DEMO");
    let rules: Vec<String> = sqlx::query_scalar("SELECT id FROM rule_sets ORDER BY effective_from").fetch_all(&pool).await.unwrap();
    assert_eq!(rules, ["UAE-2025.01", "UAE-2026.06"], "the statutory rules come with the program");
    drop_database(pool, &name).await;
}

/// A server without the demo, from nothing: company file, first account, the first employee, her own account.
#[tokio::test]
async fn without_the_demo_a_company_is_set_up_from_a_file() {
    let (pool, name) = empty_database().await;
    let first = FirstUser {
        email: "owner@example.com".into(),
        name: "Owner".into(),
        password: "a long first password".into(),
        roles: vec!["hr".into(), "finance".into()],
    };
    let config = Config { demo: false, first_user: Some(first), ..Config::for_tests() };
    let server = Server::start(config, pool.clone(), TcpListener::bind("127.0.0.1:0").await.unwrap()).await.unwrap();
    let address = server.address;
    let http = client();
    let sign_in = |email: &'static str, password: &'static str| {
        let login =
            http.post(format!("http://{address}/api/auth/login")).json(&serde_json::json!({ "email": email, "password": password }));
        async move { read(login.send().await.unwrap()).await }
    };
    let (_, signed_in) = sign_in("owner@example.com", "a long first password").await;
    let token = signed_in["access_token"].as_str().unwrap().to_owned();
    let get = |path: &str| {
        let request = http.get(format!("http://{address}{path}")).bearer_auth(&token);
        async move { read(request.send().await.unwrap()).await }
    };
    for path in ["/api/dashboard", "/api/organisation"] {
        let (status, body) = get(path).await;
        assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("no_company")), "{path}: {body}");
    }

    let example = include_str!("../../company.example.json");
    company::save(&pool, &company::Setup::read(example).unwrap()).await.unwrap();
    let renamed = example.replace("Example Trading L.L.C.", "Example Holding L.L.C.");
    company::save(&pool, &company::Setup::read(&renamed).unwrap()).await.expect("a second time changes it");
    let (status, organisation) = get("/api/organisation").await;
    assert_eq!(status, StatusCode::OK, "{organisation}");
    assert_eq!(organisation["company"]["en"], "Example Holding L.L.C.");
    assert_eq!((organisation["branches"].as_array().unwrap().len(), organisation["departments"].as_array().unwrap().len()), (1, 2));
    let (status, dashboard) = get("/api/dashboard").await;
    assert_eq!(status, StatusCode::OK, "{dashboard}");
    for (right, wrong) in [("0000000000001", "123"), ("AE070331234567890123456", "AE080331234567890123456"), ("name_ar", "name_arabic")] {
        assert!(company::Setup::read(&example.replacen(right, wrong, 1)).is_err(), "{wrong}");
    }

    // An account of an employee belongs to the person with that address; without one it could see nothing.
    let nobody = users::add(&pool, "lena@example.com", "Lena Fischer", "a long password too", &["employee".into()]).await;
    assert!(nobody.is_err(), "no employee has this address");
    let employee = serde_json::json!({
        "name": "Lena Fischer", "name_ar": "لينا فيشر", "email": "lena@example.com", "phone": "+971505550123", "nationality": "DE",
        "gender": "female", "birth_date": "1990-01-01", "branch_id": organisation["branches"][0]["id"],
        "department_id": organisation["departments"][0]["id"], "manager_id": null, "job_title": "Engineer", "job_title_ar": "مهندسة",
        "person_id": "10987654321098", "labour_card_no": "998877665", "emirates_id": ratib_engine::ids::emirates_id(1990, 7_654_321),
        "join_date": "2026-12-01", "contract": { "effective_from": "2026-12-01", "basic": "9000" },
        "bank": { "bank_name": "Example Bank", "iban": "AE070331234567890123456", "routing_code": "000000001" }
    });
    let request = http.post(format!("http://{address}/api/employees")).bearer_auth(&token).json(&employee);
    let (status, created) = read(request.send().await.unwrap()).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    users::add(&pool, "Lena@example.com", "Lena Fischer", "a long password too", &["employee".into()]).await.unwrap();
    let (status, lena) = sign_in("lena@example.com", "a long password too").await;
    assert_eq!(status, StatusCode::OK, "{lena}");
    assert_eq!(lena["me"]["employee"]["id"], created["id"], "{lena}");
    assert_eq!(lena["me"]["name"]["ar"], "لينا فيشر");

    // The demo says under each document that its people are fictional. A real company's letter must not.
    let (id, day) = (created["id"].as_str().unwrap().parse().unwrap(), "2026-12-22".parse().unwrap());
    let mut conn = pool.acquire().await.unwrap();
    for lang in [Lang::En, Lang::Ar] {
        let letter = letter_data(&mut conn, Kind::SalaryCertificate, id, lang, day, "RTB-TEST").await.unwrap();
        assert_eq!(letter["notice"], "", "{letter}");
    }
    drop(conn);
    server.stop().await;
    drop_database(pool, &name).await;
}
