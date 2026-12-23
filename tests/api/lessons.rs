//! What goes wrong first at the edges of an API, tested over HTTP: days as the web app sends them, limits on
//! every number and text, filters that really filter, rights that change at once, sign-in limits by address and by
//! address and account, CSV files with their real line numbers.

use crate::support::*;
use ratib_api::config::Config;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use uuid::Uuid;

/// Days go in as "YYYY-MM-DD" and months as "YYYY-MM", exactly as the web app sends them, in every request that has one.
#[tokio::test]
async fn days_and_months_are_read_as_the_web_app_sends_them() {
    let w = World::demo().await;
    let rohan = w.person(ROHAN).await;
    let paolo = w.employee("Paolo Reyes").await;
    let bilal = w.employee("Bilal Qureshi").await;
    let rahul = w.employee("Rahul Menon").await;
    let accepted: [(Method, String, Value, StatusCode); 6] = [
        (
            Method::POST,
            format!("/api/employees/{bilal}/time"),
            json!({ "date": "2026-12-21", "kind": "overtime", "hours": "1.5" }),
            StatusCode::CREATED,
        ),
        (
            Method::POST,
            format!("/api/employees/{rahul}/advances"),
            json!({ "principal": "3000.00", "instalment": "1000", "first_period": "2027-02", "granted_on": "2026-12-20" }),
            StatusCode::CREATED,
        ),
        (
            Method::POST,
            format!("/api/employees/{paolo}/items"),
            json!({ "category": "bonus", "label": "Spot award", "amount": "250", "start_period": "2026-12" }),
            StatusCode::CREATED,
        ),
        (Method::POST, "/api/eos/estimate".into(), json!({ "employee_id": paolo, "last_day": "2027-03-31" }), StatusCode::OK),
        (
            Method::PUT,
            "/api/holidays".into(),
            json!({ "holiday": { "day": "2027-11-30", "name": { "en": "Commemoration Day", "ar": "يوم الشهيد" }, "hijri": false, "confirmed": true } }),
            StatusCode::NO_CONTENT,
        ),
        (Method::GET, "/api/leave?from=2026-12-01&to=2027-01-31&status=pending".into(), Value::Null, StatusCode::OK),
    ];
    for (method, path, body, expected) in accepted {
        let body = (!body.is_null()).then_some(body);
        let (status, answer) = w.call(Some(&rohan), method, &path, body).await;
        assert_eq!(status, expected, "{path}: {answer}");
    }
    let team_member = w.user("member.days@qandeel.demo", &["employee"], Some("QEF1030")).await;
    let (status, body) =
        w.post(&team_member, "/api/me/leave", json!({ "kind": "annual", "start_date": "2027-02-15", "end_date": "2027-02-16" })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // A timestamp, or a day as a number: refused, and the answer names the field.
    for (body, field) in [
        (json!({ "date": "2026-12-21T00:00:00Z", "kind": "overtime", "hours": "1" }), "date"),
        (json!({ "date": 20261221, "kind": "overtime", "hours": "1" }), "date"),
    ] {
        let (status, answer) = w.post(&rohan, &format!("/api/employees/{bilal}/time"), body).await;
        assert_eq!((status, answer["field"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some(field)), "{answer}");
    }
    let (status, answer) = w
        .post(
            &rohan,
            &format!("/api/employees/{paolo}/items"),
            json!({ "category": "bonus", "label": "Award", "amount": "10", "start_period": "2026-12-01" }),
        )
        .await;
    assert_eq!((status, answer["field"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("start_period")), "{answer}");
    w.end().await;
}

#[tokio::test]
async fn every_number_and_text_has_a_limit() {
    let w = World::demo().await;
    let rohan = w.person(ROHAN).await;
    let paolo = w.employee("Paolo Reyes").await;
    let item = |amount: Value| json!({ "category": "bonus", "label": "Award", "amount": amount, "start_period": "2026-12" });
    for amount in [json!("1000000.01"), json!(1250), json!("1,250.00"), json!("12.505"), json!("-5"), json!("1e3"), json!("")] {
        let (status, answer) = w.post(&rohan, &format!("/api/employees/{paolo}/items"), item(amount.clone())).await;
        assert_eq!((status, answer["field"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("amount")), "{amount}: {answer}");
    }
    let (status, answer) =
        w.post(&rohan, &format!("/api/employees/{paolo}/time"), json!({ "date": "2026-12-21", "kind": "overtime", "hours": "16.5" })).await;
    assert_eq!((status, answer["field"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("hours")), "{answer}");
    let long = "x".repeat(301);
    let (status, answer) = w
        .post(
            &rohan,
            &format!("/api/employees/{paolo}/time"),
            json!({ "date": "2026-12-21", "kind": "overtime", "hours": "1", "note": long }),
        )
        .await;
    assert_eq!((status, answer["field"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("note")), "{answer}");
    let (status, answer) = w
        .post(
            &rohan,
            &format!("/api/employees/{paolo}/items"),
            json!({ "category": "bonus", "label": "y".repeat(81), "amount": "10", "start_period": "2026-12" }),
        )
        .await;
    assert_eq!((status, answer["field"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("label")), "{answer}");
    let (status, answer) = w.get(&rohan, &format!("/api/employees?q={}", "z".repeat(101))).await;
    assert_eq!((status, answer["field"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("q")));
    for path in ["/api/audit?limit=0", "/api/audit?limit=501", "/api/jobs/00000000-0000-0000-0000-000000000000?wait=11"] {
        let (status, answer) = w.get(&rohan, path).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{path}: {answer}");
    }
    let (status, _) = w.get(&rohan, "/api/leave?from=2020-01-01&to=2026-12-31").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "at most two years of leave at a time");
    // Nothing of it reached the database.
    let items: i64 = sqlx::query_scalar("SELECT count(*) FROM pay_items WHERE employee_id = $1 AND label = 'Award'")
        .bind(paolo)
        .fetch_one(&w.db)
        .await
        .unwrap();
    assert_eq!(items, 0);
    w.end().await;
}

#[tokio::test]
async fn every_filter_lets_in_what_it_should_and_keeps_out_the_rest() {
    let w = World::demo().await;
    let rohan = w.person(ROHAN).await;
    let leaver: (Uuid, String) =
        sqlx::query_as("SELECT id, employee_no FROM employees WHERE last_day < '2026-12-01' ORDER BY last_day LIMIT 1")
            .fetch_one(&w.db)
            .await
            .unwrap();
    let suresh = w.employee("Suresh Pillai").await;
    let paolo = w.employee("Paolo Reyes").await;
    let ids =
        |rows: &Value| rows.as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap().parse::<Uuid>().unwrap()).collect::<Vec<_>>();

    // On the test's day (22 December) Suresh has left (the 18th); somebody else is leaving at the end of January.
    let going: Uuid = sqlx::query_scalar(
        "UPDATE employees SET last_day = '2027-01-31', exit_reason = 'Resignation' WHERE employee_no = 'QEF1031' RETURNING id",
    )
    .fetch_one(&w.db)
    .await
    .unwrap();
    let (_, active) = w.get(&rohan, "/api/employees").await;
    assert!(
        ids(&active).contains(&paolo)
            && ids(&active).contains(&going)
            && !ids(&active).contains(&leaver.0)
            && !ids(&active).contains(&suresh)
    );
    let (_, left) = w.get(&rohan, "/api/employees?status=left").await;
    assert!(ids(&left).contains(&leaver.0) && ids(&left).contains(&suresh) && !ids(&left).contains(&paolo));
    let (_, leaving) = w.get(&rohan, "/api/employees?status=leaving").await;
    assert_eq!(ids(&leaving), vec![going], "{leaving}");
    let (_, everybody) = w.get(&rohan, "/api/employees?status=all").await;
    assert_eq!(ids(&everybody).len(), ids(&active).len() + ids(&left).len(), "all is active and left together");
    let (_, found) = w.get(&rohan, "/api/employees?q=Reyes").await;
    assert_eq!(ids(&found), vec![paolo]);
    for sign in ["%25", "_", "%5C"] {
        let (_, nobody) = w.get(&rohan, &format!("/api/employees?q={sign}")).await;
        assert_eq!(nobody, json!([]), "no name has a {sign} in it");
    }
    let (status, _) = w.get(&rohan, "/api/employees?status=gone").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let dubai: Uuid = sqlx::query_scalar("SELECT id FROM branches WHERE code = 'DXB'").fetch_one(&w.db).await.unwrap();
    let ahmed = w.employee("Ahmed Fahmy").await;
    let (_, in_dubai) = w.get(&rohan, &format!("/api/employees?branch={dubai}")).await;
    assert!(ids(&in_dubai).contains(&paolo) && !ids(&in_dubai).contains(&ahmed), "Ahmed works in Abu Dhabi");

    let (_, pending) = w.get(&rohan, "/api/leave?from=2026-12-01&to=2027-02-28&status=pending").await;
    let statuses: Vec<&str> = pending.as_array().unwrap().iter().map(|r| r["status"].as_str().unwrap()).collect();
    assert!(!statuses.is_empty() && statuses.iter().all(|s| *s == "pending"), "{statuses:?}");
    let (_, all) = w.get(&rohan, "/api/leave?from=2026-12-01&to=2027-02-28").await;
    assert!(all.as_array().unwrap().iter().any(|r| r["status"] == "approved"), "Ahmed's sick leave is approved");
    let (status, _) = w.get(&rohan, "/api/leave?status=waiting").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let auditor = w.person(DANIEL).await;
    let (_, locks) = w.get(&auditor, "/api/audit?action=run.lock&limit=500").await;
    let actions: Vec<&str> = locks.as_array().unwrap().iter().map(|r| r["action"].as_str().unwrap()).collect();
    assert_eq!(actions.len(), 14, "{actions:?}");
    assert!(actions.iter().all(|a| *a == "run.lock"));
    for path in [
        "/api/reports/register?period=2026-11&format=xml",
        "/api/reports/cost?from=2026-01&to=2026-11&by=team",
        "/api/reports/cost?from=2023-01&to=2026-11",
    ] {
        let (status, body) = w.get(&auditor, path).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{path}: {body}");
    }
    w.end().await;
}

#[tokio::test]
async fn a_changed_role_or_a_switched_off_account_counts_at_once() {
    let w = World::demo().await;
    let rohan = w.person(ROHAN).await;
    let (status, _) = w.get(&rohan, "/api/employees").await;
    assert_eq!(status, StatusCode::OK);
    sqlx::query("UPDATE users SET roles = '{employee}' WHERE email = $1").bind(ROHAN).execute(&w.db).await.unwrap();
    let (status, _) = w.get(&rohan, "/api/employees").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "the same token, the new role");
    sqlx::query("UPDATE users SET disabled_at = now() WHERE email = $1").bind(ROHAN).execute(&w.db).await.unwrap();
    let (status, _) = w.get(&rohan, "/api/me").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    w.end().await;
}

async fn login_from(w: &World, address: &str, email: &str, password: &str) -> StatusCode {
    w.http
        .post(w.url("/api/auth/login"))
        .header("x-forwarded-for", address)
        .json(&json!({ "email": email, "password": password }))
        .send()
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn wrong_passwords_from_one_address_do_not_lock_out_the_account_elsewhere() {
    let w = World::with(Config { proxy_hops: 1, ..Config::for_tests() }, 1).await;
    for _ in 0..8 {
        assert_eq!(login_from(&w, "203.0.113.7", LAYLA, "wrong password").await, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(login_from(&w, "203.0.113.7", LAYLA, ratib_api::demo::PASSWORD).await, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        login_from(&w, "198.51.100.20", LAYLA, ratib_api::demo::PASSWORD).await,
        StatusCode::OK,
        "Layla signs in from her own address"
    );
    // One address trying many accounts is stopped too, before any password is checked.
    let mut limited = false;
    for n in 0..41 {
        if login_from(&w, "192.0.2.99", &format!("guess{n}@qandeel.demo"), "x").await == StatusCode::TOO_MANY_REQUESTS {
            limited = true;
            break;
        }
    }
    assert!(limited, "forty tries per address in fifteen minutes");
    // A caller cannot pick its address: with one proxy, only the entry the proxy added counts.
    assert_eq!(login_from(&w, "10.9.9.9, 192.0.2.99", OMAR, ratib_api::demo::PASSWORD).await, StatusCode::TOO_MANY_REQUESTS);
    w.end().await;
}

async fn import(w: &World, hr: &Person, kind: &str, content: &str) -> Value {
    let (status, queued) = w.post(hr, "/api/imports", json!({ "kind": kind, "file_name": "upload.csv", "content": content })).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{queued}");
    let job = queued["job_id"].as_str().unwrap();
    let (_, done) = w.get(hr, &format!("/api/jobs/{job}?wait=10")).await;
    assert_eq!(done["status"], "done", "{done}");
    let id = queued["import_id"].as_str().unwrap();
    let (_, list) = w.get(hr, "/api/imports").await;
    list.as_array().unwrap().iter().find(|i| i["id"] == id).unwrap().clone()
}

#[tokio::test]
async fn a_csv_file_says_which_line_is_wrong_and_posts_nothing_until_all_are_right() {
    let w = World::demo().await;
    let rohan = w.person(ROHAN).await;
    // A blank line, a decimal comma in quotes, a missing amount, an unquoted comma, and a row for Rohan himself.
    let content = "employee_no,period,category,label,amount,label_ar\n\
                   QEF1009,2026-12,bonus,Spot award,250.00,\n\
                   \n\
                   QEF1010,2026-12,bonus,Spot award,\"1,5\",\n\
                   QEF1011,2026-12,bonus,Spot award\n\
                   QEF1012,2026-12,bonus,Spot award,1,500.00,\n\
                   QEF1004,2026-12,bonus,Own award,100,\n";
    let result = import(&w, &rohan, "items", content).await;
    assert_eq!(result["status"], "rejected", "{result}");
    let problems: Vec<(u64, &str)> =
        result["problems"].as_array().unwrap().iter().map(|p| (p["row"].as_u64().unwrap(), p["column"].as_str().unwrap())).collect();
    assert_eq!(problems, vec![(4, "amount"), (5, "amount"), (6, "row"), (7, "employee_no")], "{}", result["problems"]);
    let items: i64 = sqlx::query_scalar("SELECT count(*) FROM pay_items WHERE label = 'Spot award'").fetch_one(&w.db).await.unwrap();
    assert_eq!(items, 0, "one bad line, nothing posted");

    // The right file goes in once; a row already in the month is a problem the second time.
    let good = "employee_no,period,category,label,amount\nQEF1009,2026-12,bonus,Spot award,250.00\n";
    assert_eq!(import(&w, &rohan, "items", good).await["status"], "applied");
    let again =
        "employee_no,period,category,label,amount\nQEF1009,2026-12,bonus,Spot award,250.00\nQEF1010,2026-12,bonus,Spot award,250.00\n";
    let result = import(&w, &rohan, "items", again).await;
    assert_eq!(result["status"], "rejected");
    assert_eq!(result["problems"][0]["row"], 2, "{result}");
    w.end().await;
}

#[tokio::test]
async fn a_day_has_24_hours_in_the_form_and_in_the_file() {
    let w = World::demo().await;
    let hr = w.person(ROHAN).await;
    let someone: Uuid = sqlx::query_scalar("SELECT id FROM employees WHERE employee_no = 'QEF1009'").fetch_one(&w.db).await.unwrap();
    sqlx::query("DELETE FROM time_entries WHERE employee_id = $1").bind(someone).execute(&w.db).await.unwrap();
    let path = format!("/api/employees/{someone}/time");
    let entry = |date: &str, kind: &str, hours: &str| json!({ "date": date, "kind": kind, "hours": hours });
    // Two kinds of work at the same moment, 14 hours each: only one of them fits into the day.
    let (a, b) = tokio::join!(
        w.post(&hr, &path, entry("2026-12-16", "overtime", "14")),
        w.post(&hr, &path, entry("2026-12-16", "night_overtime", "14"))
    );
    let mut answers = [a.0.as_u16(), b.0.as_u16()];
    answers.sort();
    assert_eq!(answers, [201, 422], "{} {}", a.1, b.1);
    let (status, body) = w.post(&hr, &path, entry("2026-12-16", "rest_day", "10")).await;
    assert_eq!(status, StatusCode::CREATED, "24 hours are a day: {body}");
    // A year typed wrong: no run would ever pay it.
    let (status, body) = w.post(&hr, &path, entry("2062-12-16", "overtime", "2")).await;
    assert_eq!((status, body["field"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("date")), "{body}");

    let file = "employee_no,date,kind,hours,note\n\
                QEF1009,2026-12-17,overtime,12,\n\
                QEF1009,2026-12-17,rest_day,12.5,\n\
                QEF1009,2026-12-16,public_holiday,1,\n";
    let result = import(&w, &hr, "time", file).await;
    let problems: Vec<(u64, &str)> =
        result["problems"].as_array().unwrap().iter().map(|p| (p["row"].as_u64().unwrap(), p["column"].as_str().unwrap())).collect();
    assert_eq!(problems, [(3, "hours"), (4, "hours")], "{result}");
    let result = import(&w, &hr, "time", "employee_no,date,kind,hours,note\nQEF1009,2062-12-17,overtime,2,\n").await;
    assert_eq!(result["problems"][0]["column"], "date", "{result}");
    let result = import(&w, &hr, "items", "employee_no,period,category,label,amount\nQEF1009,2062-12,bonus,Award,250.00\n").await;
    assert_eq!(result["problems"][0]["column"], "period", "{result}");
    w.end().await;
}
