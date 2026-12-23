use crate::support::*;
use reqwest::{Method, StatusCode};
use rust_decimal::Decimal;
use serde_json::json;
use uuid::Uuid;

/// A member of Priya Nair's team, signed in.
async fn team_member(w: &World) -> Person {
    let no: String = sqlx::query_scalar(
        "SELECT e.employee_no FROM employees e JOIN users u ON u.employee_id = e.manager_id
          WHERE u.email = $1 AND e.last_day IS NULL AND e.join_date < '2025-01-01' ORDER BY e.employee_no LIMIT 1",
    )
    .bind(PRIYA)
    .fetch_one(&w.db)
    .await
    .unwrap();
    w.user("team.member@qandeel.demo", &["employee"], Some(&no)).await
}

#[tokio::test]
async fn the_team_lead_decides_on_her_teams_leave_but_not_her_own() {
    let w = World::demo().await;
    let member = team_member(&w).await;
    let priya = w.person(PRIYA).await;
    let (status, body) = w
        .post(
            &member,
            "/api/me/leave",
            json!({ "kind": "annual", "start_date": "2027-02-01", "end_date": "2027-02-05", "reason": "Family visit" }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let id = body["id"].as_str().unwrap().to_owned();
    let (_, pending) = w.get(&priya, "/api/leave?status=pending&from=2026-12-01&to=2027-12-31").await;
    let row = pending.as_array().unwrap().iter().find(|r| r["id"] == id.as_str()).expect("the request is in her list").clone();
    assert_eq!(row["can_decide"], true);
    assert!(row["days"].as_i64().unwrap() >= 4);
    // Another employee cannot decide on it.
    let outsider = w.user("outsider@qandeel.demo", &["employee"], Some("QEF1050")).await;
    let (status, _) = w.post(&outsider, &format!("/api/leave/{id}/decision"), json!({ "approve": true })).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, body) = w.post(&priya, &format!("/api/leave/{id}/decision"), json!({ "approve": true, "note": "Enjoy" })).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = w.post(&priya, &format!("/api/leave/{id}/decision"), json!({ "approve": false })).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("decided")));

    // Her own pending request from the demo goes to HR.
    let own: Uuid = sqlx::query_scalar("SELECT id FROM leave_requests WHERE employee_id = $1 AND status = 'pending'")
        .bind(priya.employee_id.unwrap())
        .fetch_one(&w.db)
        .await
        .unwrap();
    let (status, body) = w.post(&priya, &format!("/api/leave/{own}/decision"), json!({ "approve": true })).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, _) = w.post(&w.person(AISHA).await, &format!("/api/leave/{own}/decision"), json!({ "approve": true })).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    w.end().await;
}

#[tokio::test]
async fn requests_that_cannot_be_right_are_refused() {
    let w = World::demo().await;
    let member = team_member(&w).await;
    let cases = [
        (json!({ "kind": "annual", "start_date": "2027-03-10", "end_date": "2027-03-01" }), "end_date"),
        (json!({ "kind": "annual", "start_date": "2027-01-04", "end_date": "2027-06-30" }), "balance"),
        (json!({ "kind": "maternity", "start_date": "2027-03-01", "end_date": "2027-04-30" }), "kind"),
    ];
    for (request, what) in cases {
        let (status, body) = w.post(&member, "/api/me/leave", request).await;
        assert!(matches!(status, StatusCode::UNPROCESSABLE_ENTITY | StatusCode::CONFLICT), "{what}: {status} {body}");
    }
    // The same days twice.
    let days = json!({ "kind": "annual", "start_date": "2027-04-05", "end_date": "2027-04-06" });
    let (status, _) = w.post(&member, "/api/me/leave", days.clone()).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, body) = w.post(&member, "/api/me/leave", days).await;
    assert!(matches!(status, StatusCode::UNPROCESSABLE_ENTITY | StatusCode::CONFLICT), "{body}");
    w.end().await;
}

#[tokio::test]
async fn the_leave_balance_counts_what_was_taken_and_what_waits() {
    let w = World::demo().await;
    let priya = w.person(PRIYA).await;
    let (status, balance) = w.get(&priya, "/api/me/leave/balance?as_of=2026-12-22").await;
    assert_eq!(status, StatusCode::OK, "{balance}");
    let accrued = money_or_number(&balance["annual_accrued"]);
    let taken = money_or_number(&balance["annual_taken"]);
    let pending = money_or_number(&balance["annual_pending"]);
    let left = money_or_number(&balance["annual_balance"]);
    assert!(accrued > Decimal::from(100), "seven years of 30 days: {accrued}");
    assert_eq!(pending, Decimal::from(4), "her year-end trip waits for HR");
    // The balance is what was earned and not taken; what waits for a decision is shown beside it, not taken off.
    assert_eq!(left, accrued - taken);
    assert!(balance["entitlements"].as_array().unwrap().iter().any(|e| e["kind"] == "sick"));
    w.end().await;
}

#[tokio::test]
async fn a_request_past_the_last_day_can_only_be_rejected() {
    let w = World::demo().await;
    let hr = w.person(AISHA).await;
    // In the demo as it is written, every request that waits can still be approved (Suresh Pillai, who leaves this
    // month, has none after his last day).
    let (_, waiting) = w.get(&hr, "/api/leave?status=pending&from=2026-12-01&to=2027-12-31").await;
    let stuck: Vec<&serde_json::Value> = waiting.as_array().unwrap().iter().filter(|r| r["can_approve"] != true).collect();
    assert!(stuck.is_empty() && !waiting.as_array().unwrap().is_empty(), "{stuck:?}");
    let member = team_member(&w).await;
    let priya = w.person(PRIYA).await;
    let (status, body) =
        w.post(&member, "/api/me/leave", json!({ "kind": "annual", "start_date": "2027-02-01", "end_date": "2027-02-04" })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let id = body["id"].as_str().unwrap().to_owned();
    let row = |list: serde_json::Value| list.as_array().unwrap().iter().find(|r| r["id"] == id.as_str()).cloned().unwrap();
    let path = "/api/leave?status=pending&from=2027-01-01&to=2027-03-31";
    let r = row(w.get(&priya, path).await.1);
    assert_eq!((&r["can_decide"], &r["can_approve"]), (&json!(true), &json!(true)), "{r}");
    // The employee resigns, and the last day comes before the leave: only a rejection is left.
    let exit = json!({ "last_day": "2027-01-20", "reason": "Resignation" });
    let (status, body) = w.post(&hr, &format!("/api/employees/{}/exit", member.employee_id.unwrap()), exit).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let r = row(w.get(&priya, path).await.1);
    assert_eq!((&r["can_decide"], &r["can_approve"]), (&json!(true), &json!(false)), "{r}");
    let (status, body) = w.post(&priya, &format!("/api/leave/{id}/decision"), json!({ "approve": true })).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("not_employed")), "{body}");
    let (status, body) = w.post(&priya, &format!("/api/leave/{id}/decision"), json!({ "approve": false, "note": "Leaving us" })).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    w.end().await;
}

/// Most people take their leave every year: nobody carries years of it, and the month shows who is away.
#[tokio::test]
async fn nobody_in_the_demo_carries_years_of_leave() {
    let w = World::demo().await;
    let omar = w.person(OMAR).await;
    let (status, provisions) = w.get(&omar, "/api/reports/provisions?period=2026-11").await;
    assert_eq!(status, StatusCode::OK, "{provisions}");
    let rows = provisions["rows"].as_array().unwrap();
    assert!(rows.len() > 100, "{}", rows.len());
    let left: Vec<Decimal> = rows.iter().map(|r| money_or_number(&r["leave_days"])).collect();
    let most = left.iter().max().unwrap();
    assert!(*most <= Decimal::from(60), "the most anybody has left: {most}");
    let layla = w.person(LAYLA).await.employee_id.unwrap().to_string();
    let hers = rows.iter().find(|r| r["employee_id"] == layla.as_str()).unwrap();
    assert!(money_or_number(&hers["leave_days"]) <= Decimal::from(45), "eight years of service, leave taken each year: {hers}");
    // In the fourteen months of history, nearly everybody who was there all along took annual leave.
    let (there, took): (i64, i64) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE EXISTS (SELECT 1 FROM leave_requests l WHERE l.employee_id = e.id AND l.kind = 'annual'
                                           AND l.status = 'approved' AND l.start_date >= '2025-10-01' AND l.start_date < '2026-12-01'))
           FROM employees e WHERE e.join_date < '2025-04-01' AND (e.last_day IS NULL OR e.last_day > '2026-11-30')",
    )
    .fetch_one(&w.db)
    .await
    .unwrap();
    assert!(took * 10 >= there * 9, "{took} of {there}");
    // Nobody is on a time sheet while on leave: not on yearly leave, not on the sick or the maternity leave of the story.
    let away: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM time_entries t JOIN leave_requests l ON l.employee_id = t.employee_id AND l.status = 'approved'
                                          AND t.work_date BETWEEN l.start_date AND l.end_date",
    )
    .fetch_one(&w.db)
    .await
    .unwrap();
    assert_eq!(away, 0, "time entries on days of leave");
    // The end of December: people away, and requests that wait for HR.
    let hr = w.person(AISHA).await;
    let (_, december) = w.get(&hr, "/api/leave?from=2026-12-22&to=2026-12-31").await;
    let count = |status: &str| december.as_array().unwrap().iter().filter(|r| r["status"] == status && r["kind"] == "annual").count();
    assert!(count("approved") >= 3 && count("pending") >= 2, "{december}");
    w.end().await;
}

fn money_or_number(v: &serde_json::Value) -> Decimal {
    match v {
        serde_json::Value::String(s) => s.parse().unwrap(),
        other => other.to_string().parse().unwrap(),
    }
}

#[tokio::test]
async fn an_approved_leave_reaches_the_open_run() {
    let w = World::demo().await;
    let hr = w.person(AISHA).await;
    let run = w.run_of("2026-12").await;
    w.prepare(&hr, run).await;
    let member = team_member(&w).await;
    let (_, body) =
        w.post(&member, "/api/me/leave", json!({ "kind": "unpaid", "start_date": "2026-12-28", "end_date": "2026-12-29" })).await;
    let id = body["id"].as_str().unwrap().to_owned();
    let (status, _) = w.post(&w.person(PRIYA).await, &format!("/api/leave/{id}/decision"), json!({ "approve": true })).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, detail) = w.get(&hr, &format!("/api/runs/{run}")).await;
    assert_eq!(detail["run"]["stale"], true, "the run waits for a new calculation");
    w.end().await;
}

/// Most site staff have no account: HR enters their leave, and it reaches the payroll like any other.
#[tokio::test]
async fn hr_enters_the_leave_of_staff_without_an_account() {
    let w = World::demo().await;
    let hr = w.person(AISHA).await;
    let run = w.run_of("2026-12").await;
    w.prepare(&hr, run).await;
    let worker: Uuid = sqlx::query_scalar(
        "SELECT id FROM employees e WHERE last_day IS NULL AND NOT EXISTS (SELECT 1 FROM users u WHERE u.employee_id = e.id)
            AND NOT EXISTS (SELECT 1 FROM leave_requests l WHERE l.employee_id = e.id AND l.end_date >= '2026-12-01')
          ORDER BY employee_no LIMIT 1",
    )
    .fetch_one(&w.db)
    .await
    .unwrap();
    let path = format!("/api/employees/{worker}/leave");
    let sick = json!({ "kind": "sick", "start_date": "2026-12-20", "end_date": "2026-12-21", "reason": "Medical certificate" });
    for other in [PRIYA, OMAR, DANIEL] {
        let (status, _) = w.post(&w.person(other).await, &path, sick.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{other}");
    }
    let (status, body) = w.post(&hr, &path, sick).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let decision = format!("/api/leave/{}/decision", body["id"].as_str().unwrap());
    let (status, body) = w.post(&w.person(ROHAN).await, &decision, json!({ "approve": true })).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (_, detail) = w.get(&hr, &format!("/api/runs/{run}")).await;
    assert_eq!(detail["run"]["stale"], true, "the run waits for a new calculation");
    w.end().await;
}

/// Art. 29(7): rest days inside an annual leave are leave. Art. 32: leave for an occasion has a limit.
#[tokio::test]
async fn leave_is_counted_and_limited_as_the_law_does() {
    let w = World::demo().await;
    let member = team_member(&w).await;
    // Thursday to Monday: five days, whatever the rest days of the contract.
    let (status, body) =
        w.post(&member, "/api/me/leave", json!({ "kind": "annual", "start_date": "2027-02-04", "end_date": "2027-02-08" })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let days: i32 =
        sqlx::query_scalar("SELECT days FROM leave_requests WHERE id = $1::uuid").bind(body["id"].as_str()).fetch_one(&w.db).await.unwrap();
    assert_eq!(days, 5);
    for (kind, from, to, allowed) in [
        ("parental", "2027-03-01", "2027-03-09", false),
        ("bereavement", "2027-03-01", "2027-03-06", false),
        ("bereavement", "2027-03-01", "2027-03-05", true),
        ("study", "2027-05-03", "2027-05-07", true),
        ("study", "2027-06-07", "2027-06-16", false),
    ] {
        let (status, body) = w.post(&member, "/api/me/leave", json!({ "kind": kind, "start_date": from, "end_date": to })).await;
        if allowed {
            assert_eq!(status, StatusCode::CREATED, "{kind}: {body}");
        } else {
            assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("not_enough_leave")), "{kind}: {body}");
        }
    }
    w.end().await;
}

/// The paid sick days start after probation (Art. 31), and again with each year of service.
#[tokio::test]
async fn sick_days_belong_to_the_year_of_service_after_probation() {
    let w = World::demo().await;
    let hr = w.person(AISHA).await;
    let someone: Uuid = sqlx::query_scalar(
        "SELECT id FROM employees WHERE last_day IS NULL AND NOT EXISTS (SELECT 1 FROM leave_requests l WHERE l.employee_id = employees.id AND l.kind = 'sick')
          ORDER BY employee_no LIMIT 1",
    )
    .fetch_one(&w.db)
    .await
    .unwrap();
    // Joined on 10 November 2025, in probation until 9 May 2026.
    sqlx::query("UPDATE employees SET join_date = '2025-11-10', probation_end = '2026-05-09' WHERE id = $1")
        .bind(someone)
        .execute(&w.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO leave_requests (id, employee_id, kind, start_date, end_date, days, status, reason)
         SELECT gen_random_uuid(), $1, 'sick', d::date, d::date + 5, 6, 'approved', 'Certificate'
           FROM unnest(ARRAY['2026-05-07', '2026-09-01', '2026-11-08']::date[]) d",
    )
    .bind(someone)
    .execute(&w.db)
    .await
    .unwrap();
    let left = |as_of: &str| {
        let (w, hr, path) = (&w, &hr, format!("/api/employees/{someone}/leave/balance?as_of={as_of}"));
        async move {
            let (status, b) = w.get(hr, &path).await;
            assert_eq!(status, StatusCode::OK, "{b}");
            let n = |k: &str| b[k].as_i64().unwrap();
            (n("sick_used"), n("sick_full_pay_left"), n("sick_half_pay_left"))
        }
    };
    assert_eq!(left("2026-05-08").await, (0, 0, 0), "in probation nothing is paid");
    assert_eq!(left("2026-08-01").await, (3, 12, 30), "10 to 12 May");
    assert_eq!(left("2026-11-09").await, (11, 4, 30), "and 1 to 6 September, 8 and 9 November");
    assert_eq!(left("2026-12-01").await, (4, 11, 30), "a new year of service from 10 November");
    w.end().await;
}

/// Art. 30: 45 days at full pay, 15 at half pay and at most 45 more without pay, for one birth.
#[tokio::test]
async fn maternity_leave_ends_with_the_days_of_the_law() {
    let w = World::demo().await;
    let hr = w.person(AISHA).await;
    let mother: Uuid = sqlx::query_scalar(
        "SELECT id FROM employees e WHERE gender = 'female' AND last_day IS NULL AND join_date < '2025-01-01' AND employee_no > 'QEF1010'
            AND NOT EXISTS (SELECT 1 FROM leave_requests l WHERE l.employee_id = e.id AND l.end_date >= '2026-06-01')
          ORDER BY employee_no LIMIT 1",
    )
    .fetch_one(&w.db)
    .await
    .unwrap();
    let ask = |from: &str, to: &str| {
        let body = json!({ "kind": "maternity", "start_date": from, "end_date": to });
        let (w, hr) = (&w, &hr);
        async move { w.post(hr, &format!("/api/employees/{mother}/leave"), body).await }
    };
    // 106 days at once, then 60 and 45 for the same birth: 105 in all, and not one more, before or after.
    let (status, body) = ask("2027-02-01", "2027-05-17").await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("not_enough_leave")), "{body}");
    for (from, to) in [("2027-02-01", "2027-04-01"), ("2027-04-02", "2027-05-16")] {
        let (status, body) = ask(from, to).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }
    for (from, to) in [("2027-05-17", "2027-05-17"), ("2027-01-31", "2027-01-31")] {
        let (status, body) = ask(from, to).await;
        assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("not_enough_leave")), "{body}");
    }
    // Another child, more than half a year later.
    let (status, body) = ask("2028-03-01", "2028-04-29").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    w.end().await;
}

#[tokio::test]
async fn a_holiday_inside_a_study_leave_uses_up_no_day_of_it() {
    let w = World::demo().await;
    let (hr, member) = (w.person(AISHA).await, team_member(&w).await);
    let (status, body) =
        w.post(&member, "/api/me/leave", json!({ "kind": "study", "start_date": "2027-05-03", "end_date": "2027-05-06" })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let days = || {
        let (db, id) = (w.db.clone(), body["id"].as_str().unwrap().to_owned());
        async move { sqlx::query_scalar::<_, i32>("SELECT days FROM leave_requests WHERE id = $1::uuid").bind(id).fetch_one(&db).await.unwrap() }
    };
    assert_eq!(days().await, 4);
    let holiday =
        json!({ "holiday": { "day": "2027-05-05", "name": { "en": "Extra day", "ar": "يوم إضافي" }, "hijri": false, "confirmed": true } });
    let (status, answer) = w.call(Some(&hr), Method::PUT, "/api/holidays", Some(holiday)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
    assert_eq!(days().await, 3);
    let (status, answer) = w.call(Some(&hr), Method::DELETE, "/api/holidays/2027-05-05", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
    assert_eq!(days().await, 4);
    w.end().await;
}
