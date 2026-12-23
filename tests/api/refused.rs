//! What a browser, a script or a bad file can send that is wrong: the answer is a problem that names the field, never
//! a 500, never silence.

use crate::support::*;
use reqwest::{Method, StatusCode, header};
use serde_json::{Value, json};
use uuid::Uuid;

/// Sends the body as it is and checks that the answer is problem JSON. Gives the status, the code and the field.
async fn problem(w: &World, who: Option<&Person>, method: Method, path: &str, body: Option<(&str, String)>) -> (u16, String, String) {
    let mut request = w.http.request(method, w.url(path));
    if let Some(who) = who {
        request = request.bearer_auth(&who.token);
    }
    if let Some((kind, body)) = body {
        request = request.header(header::CONTENT_TYPE, kind).body(body);
    }
    let response = request.send().await.unwrap();
    let kind = response.headers().get(header::CONTENT_TYPE).map(|v| v.to_str().unwrap().to_owned()).unwrap_or_default();
    let (status, body) = read(response).await;
    assert_eq!(kind, "application/problem+json", "{path}: {status} {body}");
    assert_eq!(body["status"], status.as_u16(), "{body}");
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    (status.as_u16(), text(&body["code"]), text(&body["field"]))
}

const JSON: &str = "application/json";

#[tokio::test]
async fn every_refusal_is_problem_json() {
    let w = World::demo().await;
    let hr = w.person(ROHAN).await;
    let hr = Some(&hr);
    let code = |r: (u16, String, String)| (r.0, r.1);
    assert_eq!(code(problem(&w, hr, Method::GET, "/api/nothing", None).await), (404, "not_found".into()));
    assert_eq!(code(problem(&w, hr, Method::PATCH, "/api/runs", None).await), (405, "method_not_allowed".into()));
    let broken = Some((JSON, "{\"period\": ".to_owned()));
    assert_eq!(code(problem(&w, hr, Method::POST, "/api/runs", broken).await), (422, "invalid".into()));
    let form = Some(("application/x-www-form-urlencoded", "period=2027-01".to_owned()));
    assert_eq!(code(problem(&w, hr, Method::POST, "/api/runs", form).await), (415, "json_expected".into()));
    let huge = json!({ "kind": "time", "file_name": "a.csv", "content": "x".repeat(4_000_000) }).to_string();
    assert_eq!(code(problem(&w, hr, Method::POST, "/api/imports", Some((JSON, huge))).await), (413, "too_large".into()));
    let run = w.run_of("2026-11").await;
    let bad_lock = Some((JSON, "[1".to_owned()));
    assert_eq!(code(problem(&w, hr, Method::POST, &format!("/api/runs/{run}/lock"), bad_lock).await), (422, "invalid".into()));
    w.end().await;
}

#[tokio::test]
async fn pay_is_never_kept_by_a_browser_or_a_proxy() {
    let w = World::demo().await;
    let hr = w.person(ROHAN).await;
    let run = w.run_of("2026-11").await;
    for path in [
        "/api/employees".to_owned(),
        format!("/api/runs/{run}/payslips"),
        "/api/me".to_owned(),
        "/api/reports/register?period=2026-11&format=csv".to_owned(),
    ] {
        let response = w.fetch(&hr, &path).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let kept = response.headers().get(header::CACHE_CONTROL).map(|v| v.to_str().unwrap().to_owned()).unwrap_or_default();
        assert!(kept.contains("no-store"), "{path}: {kept:?}");
    }
    w.end().await;
}

#[tokio::test]
async fn a_nul_character_is_a_wrong_value_not_a_crash() {
    let w = World::demo().await;
    let hr = w.person(ROHAN).await;
    let suresh = w.employee("Suresh Pillai").await;
    let posts = [
        ("/api/auth/login".to_owned(), json!({ "email": "a\u{0}@b.c", "password": "whatever it is" })),
        (format!("/api/employees/{suresh}/time"), json!({ "date": "2026-12-21", "kind": "overtime", "hours": "1", "note": "a\u{0}b" })),
        ("/api/imports".to_owned(), json!({ "kind": "time", "file_name": "a.csv", "content": "employee_no,date\u{0}" })),
    ];
    for (path, body) in posts {
        let answer = problem(&w, Some(&hr), Method::POST, &path, Some((JSON, body.to_string()))).await;
        assert_eq!((answer.0, answer.1.as_str()), (422, "invalid"), "{path}");
    }
    for path in ["/api/employees?q=%00", "/api/audit?action=%00"] {
        assert_eq!(problem(&w, Some(&hr), Method::GET, path, None).await.0, 422, "{path}");
    }
    w.end().await;
}

#[tokio::test]
async fn a_parameter_that_does_not_exist_is_refused() {
    let w = World::demo().await;
    let hr = w.person(ROHAN).await;
    let job = Uuid::now_v7();
    for path in [
        "/api/employees?brnch=1".to_owned(),
        "/api/leave?state=pending".to_owned(),
        "/api/audit?actor=somebody".to_owned(),
        "/api/holidays?jahr=2026".to_owned(),
        "/api/me/leave/balance?day=2026-12-01".to_owned(),
        "/api/reports/register?period=2026-11&fromat=csv".to_owned(),
        "/api/reports/cost?from=2026-11&to=2026-11&group=branch".to_owned(),
        format!("/api/jobs/{job}?waiting=5"),
    ] {
        let answer = problem(&w, Some(&hr), Method::GET, &path, None).await;
        assert_eq!((answer.0, answer.2.as_str()), (422, "query"), "{path}");
    }
    w.end().await;
}

#[tokio::test]
async fn an_id_that_names_nothing_is_not_found() {
    let w = World::demo().await;
    let hr = w.person(ROHAN).await;
    let nobody = Uuid::now_v7();
    let item = json!({ "category": "bonus", "label": "Bonus", "amount": "100", "start_period": "2026-12" });
    let advance = json!({ "principal": "500", "instalment": "100", "first_period": "2027-01", "granted_on": "2026-12-20" });
    let calls: [(Method, String, Option<Value>); 4] = [
        (Method::GET, format!("/api/runs/{nobody}/payslips"), None),
        (Method::POST, "/api/documents".into(), Some(json!({ "kind": "salary_certificate", "employee_id": nobody }))),
        (Method::POST, format!("/api/employees/{nobody}/items"), Some(item)),
        (Method::POST, format!("/api/employees/{nobody}/advances"), Some(advance)),
    ];
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log").fetch_one(&w.db).await.unwrap();
    for (method, path, body) in calls {
        let answer = problem(&w, Some(&hr), method, &path, body.map(|b| (JSON, b.to_string()))).await;
        assert_eq!((answer.0, answer.1.as_str()), (404, "not_found"), "{path}");
    }
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log").fetch_one(&w.db).await.unwrap();
    assert_eq!(after, before, "nothing was read, nothing is logged");
    w.end().await;
}

async fn employee(w: &World, n: u64) -> Value {
    let branch: Uuid = sqlx::query_scalar("SELECT id FROM branches WHERE code = 'DXB'").fetch_one(&w.db).await.unwrap();
    let department: Uuid = sqlx::query_scalar("SELECT id FROM departments WHERE code = 'FM'").fetch_one(&w.db).await.unwrap();
    json!({
        "name": "Lalitha Venkat", "name_ar": "لاليثا فينكات", "email": format!("lalitha{n}@qandeel.demo"), "phone": "+971505550199",
        "nationality": "IN", "gender": "female", "birth_date": "1994-07-21", "branch_id": branch, "department_id": department,
        "manager_id": null, "job_title": "Site Coordinator", "job_title_ar": "منسقة موقع", "person_id": format!("{}", 10_987_654_321_000 + n),
        "labour_card_no": "998877665", "emirates_id": ratib_engine::ids::emirates_id(1994, 7_654_300 + n as u32), "join_date": "2026-12-20",
        "contract": { "effective_from": "2026-12-20", "basic": "4800", "housing": "1700", "transport": "500", "other": "0" },
        "bank": { "bank_name": "Mangrove Bank", "iban": "AE070331234567890123456", "routing_code": "806110103" }
    })
}

#[tokio::test]
async fn a_new_employees_form_names_the_field_that_is_wrong() {
    let w = World::demo().await;
    let hr = w.person(ROHAN).await;
    let good = employee(&w, 1).await;
    let mut national = good.clone();
    national["nationality"] = json!("AE");
    let cases: Vec<(&Value, &str, Value)> = vec![
        (&good, "labour_card_no", json!("LC-12345")),
        (&good, "labour_card_no", json!("1234")),
        (&good, "branch_id", json!(Uuid::now_v7())),
        (&good, "department_id", json!(Uuid::now_v7())),
        (&good, "manager_id", json!(Uuid::now_v7())),
        (&good, "birth_date", json!("2015-03-01")),
        (&good, "birth_date", json!("0194-07-21")),
        (&good, "join_date", json!("0026-12-20")),
        (&national, "pension_scheme", json!("the_best_one")),
        (&national, "pension_scheme", json!("")),
        (&good, "email", json!("a b@c d")),
    ];
    for (base, field, value) in cases {
        let mut bad = base.clone();
        bad[field] = value.clone();
        if field == "join_date" {
            bad["contract"]["effective_from"] = value.clone();
        }
        let answer = problem(&w, Some(&hr), Method::POST, "/api/employees", Some((JSON, bad.to_string()))).await;
        assert_eq!((answer.0, answer.2.as_str()), (422, field), "{field} = {value}");
    }
    let (status, body) = w.post(&hr, "/api/employees", good).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    // The same person again: which of the identifiers is in use.
    for field in ["email", "person_id", "emirates_id"] {
        let mut second = employee(&w, 2).await;
        second[field] = employee(&w, 1).await[field].clone();
        let answer = problem(&w, Some(&hr), Method::POST, "/api/employees", Some((JSON, second.to_string()))).await;
        assert_eq!(answer, (409, "duplicate".into(), field.into()));
    }
    w.end().await;
}

#[tokio::test]
async fn two_people_hired_at_the_same_moment_get_two_numbers() {
    let w = World::demo().await;
    let hr = w.person(ROHAN).await;
    let forms = [employee(&w, 1).await, employee(&w, 2).await, employee(&w, 3).await, employee(&w, 4).await];
    let [a, b, c, d] = forms.map(|form| w.post(&hr, "/api/employees", form));
    let (a, b, c, d) = tokio::join!(a, b, c, d);
    for (status, body) in [a, b, c, d] {
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }
    w.end().await;
}

#[tokio::test]
async fn a_long_leave_calendar_is_whole() {
    let w = World::demo().await;
    let hr = w.person(ROHAN).await;
    // 700 more requests in the last year: a big company, or two years of a small one.
    sqlx::query(
        "INSERT INTO leave_requests (id, employee_id, kind, start_date, end_date, days, status, reason)
         SELECT gen_random_uuid(), (SELECT id FROM employees WHERE employee_no = 'QEF1009'), 'unpaid', '2026-01-01', '2026-01-01', 1, 'rejected', ''
           FROM generate_series(1, 700)",
    )
    .execute(&w.db)
    .await
    .unwrap();
    let all: i64 = sqlx::query_scalar("SELECT count(*) FROM leave_requests WHERE start_date <= '2026-12-31' AND end_date >= '2026-01-01'")
        .fetch_one(&w.db)
        .await
        .unwrap();
    let (status, rows) = w.get(&hr, "/api/leave?from=2026-01-01&to=2026-12-31").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows.as_array().unwrap().len() as i64, all, "no row is left out in silence");
    w.end().await;
}

#[tokio::test]
async fn nobody_certifies_a_job_that_has_ended() {
    let w = World::demo().await;
    let hr = w.person(ROHAN).await;
    let left: Uuid = sqlx::query_scalar("SELECT id FROM employees WHERE last_day < '2026-12-01' LIMIT 1").fetch_one(&w.db).await.unwrap();
    let request = json!({ "kind": "salary_certificate", "employee_id": left });
    let answer = problem(&w, Some(&hr), Method::POST, "/api/documents", Some((JSON, request.to_string()))).await;
    assert_eq!((answer.0, answer.1.as_str()), (409, "not_employed"));
    w.end().await;
}

#[tokio::test]
async fn pay_after_the_last_day_is_refused_at_once() {
    let w = World::demo().await;
    let hr = w.person(ROHAN).await;
    let left: Uuid = sqlx::query_scalar("SELECT id FROM employees WHERE last_day < '2026-12-01' LIMIT 1").fetch_one(&w.db).await.unwrap();
    let bonus = json!({ "category": "bonus", "label": "Goodbye bonus", "amount": "100", "start_period": "2026-12" });
    let answer = problem(&w, Some(&hr), Method::POST, &format!("/api/employees/{left}/items"), Some((JSON, bonus.to_string()))).await;
    assert_eq!((answer.0, answer.2.as_str()), (422, "start_period"), "no run would ever pay it");
    let advance = json!({ "principal": "500", "instalment": "100", "first_period": "2027-01", "granted_on": "2026-12-20" });
    let answer = problem(&w, Some(&hr), Method::POST, &format!("/api/employees/{left}/advances"), Some((JSON, advance.to_string()))).await;
    assert_eq!((answer.0, answer.2.as_str()), (422, "first_period"), "nothing is left to recover it from");
    w.end().await;
}

#[tokio::test]
async fn a_withdrawn_salary_file_is_not_handed_out_any_more() {
    let w = World::demo().await;
    let (hr, finance) = (w.person(ROHAN).await, w.person(OMAR).await);
    let run = w.run_of("2026-12").await;
    w.approve(&hr, &finance, run).await;
    let (_, files) = w.post(&finance, &format!("/api/runs/{run}/wps"), json!({})).await;
    let path = format!("/api/wps/{}/download", files[0]["id"].as_str().unwrap());
    assert_eq!(w.fetch(&finance, &path).await.status(), StatusCode::OK);
    let (status, body) = w.post(&finance, &format!("/api/runs/{run}/reopen"), json!({ "note": "Overtime was wrong" })).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let answer = problem(&w, Some(&finance), Method::GET, &path, None).await;
    assert_eq!((answer.0, answer.1.as_str()), (409, "wps_withdrawn"), "the bank would pay the old amounts");
    w.end().await;
}

#[tokio::test]
async fn a_slip_of_the_finger_in_a_year_is_refused() {
    let w = World::demo().await;
    let hr = w.person(ROHAN).await;
    for day in ["0026-12-20", "2226-12-20"] {
        let answer = problem(&w, Some(&hr), Method::GET, &format!("/api/me/leave/balance?as_of={day}"), None).await;
        assert_eq!((answer.0, answer.2.as_str()), (422, "as_of"), "{day}");
        let holiday = json!({ "holiday": { "day": day, "name": { "en": "Holiday", "ar": "عطلة" }, "hijri": false, "confirmed": true } });
        let answer = problem(&w, Some(&hr), Method::PUT, "/api/holidays", Some((JSON, holiday.to_string()))).await;
        assert_eq!((answer.0, answer.2.as_str()), (422, "day"), "{day}");
    }
    w.end().await;
}
