//! Salaries are private: who may read whose pay, by which way, and what the audit log says about it afterwards.

use crate::support::*;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use uuid::Uuid;

/// The newest `salary.read` rows of a person since `after`: (entity, subject, details).
async fn reads(w: &World, who: &Person, after: i64) -> Vec<(String, Option<Uuid>, Value)> {
    sqlx::query_as(
        "SELECT entity, subject_employee, details FROM audit_log WHERE action = 'salary.read' AND actor_id = $1 AND seq > $2 ORDER BY seq",
    )
    .bind(who.id)
    .bind(after)
    .fetch_all(&w.db)
    .await
    .unwrap()
}

async fn last_seq(w: &World) -> i64 {
    sqlx::query_scalar("SELECT max(seq) FROM audit_log").fetch_one(&w.db).await.unwrap()
}

/// Asks for a document and waits until the job queue has made it.
async fn document(w: &World, who: &Person, request: Value) -> String {
    let (status, started) = w.post(who, "/api/documents", request).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    for _ in 0..6 {
        let (_, job) = w.get(who, &format!("/api/jobs/{}?wait=10", started["job_id"].as_str().unwrap())).await;
        assert_ne!(job["status"], "failed", "{job}");
        if job["status"] == "done" {
            return job["result"]["document_id"].as_str().unwrap().to_owned();
        }
    }
    panic!("the document took too long");
}

#[tokio::test]
async fn a_draft_payslip_pdf_is_not_shown_to_the_employee_before_approval() {
    let w = World::demo().await;
    let (hr, priya) = (w.person(ROHAN).await, w.person(PRIYA).await);
    let run = w.run_of("2026-12").await;
    w.prepare(&hr, run).await;
    let me = priya.employee_id.unwrap();
    let slip: Uuid = sqlx::query_scalar("SELECT id FROM payslips WHERE run_id = $1 AND employee_id = $2")
        .bind(run)
        .bind(me)
        .fetch_one(&w.db)
        .await
        .unwrap();
    // HR looks at the draft as a PDF.
    let draft = document(&w, &hr, json!({ "kind": "payslip", "employee_id": me, "payslip_id": slip })).await;
    assert_eq!(w.fetch(&hr, &format!("/api/documents/{draft}")).await.status(), StatusCode::OK);
    // She neither sees it in her list nor can fetch it, exactly like the payslip itself.
    let (_, mine) = w.get(&priya, "/api/me/documents").await;
    assert!(mine.as_array().unwrap().iter().all(|d| d["id"] != draft.as_str()), "{mine}");
    assert_eq!(w.fetch(&priya, &format!("/api/documents/{draft}")).await.status(), StatusCode::NOT_FOUND);
    // A letter is hers at once.
    let letter = document(&w, &hr, json!({ "kind": "salary_certificate", "employee_id": me })).await;
    assert_eq!(w.fetch(&priya, &format!("/api/documents/{letter}")).await.status(), StatusCode::OK);
    // Approved: now she may see a payslip PDF, but this one still says "draft", so it stays with HR.
    let (status, body) = w.post(&hr, &format!("/api/runs/{run}/submit"), json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = w.post(&w.person(OMAR).await, &format!("/api/runs/{run}/approve"), json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(w.fetch(&priya, &format!("/api/documents/{draft}")).await.status(), StatusCode::NOT_FOUND);
    let released = document(&w, &hr, json!({ "kind": "payslip", "employee_id": me, "payslip_id": slip })).await;
    assert_eq!(w.fetch(&priya, &format!("/api/documents/{released}")).await.status(), StatusCode::OK);
    w.end().await;
}

#[tokio::test]
async fn every_way_to_somebodys_pay_is_in_the_log() {
    let w = World::demo().await;
    let (hr, finance, auditor) = (w.person(AISHA).await, w.person(OMAR).await, w.person(DANIEL).await);
    let run = w.run_of("2026-12").await;
    w.prepare(&hr, run).await;
    let suresh = w.employee("Suresh Pillai").await;

    // The issues of a run name people with their net pay ("Net pay 6,120.00 against 4,800.00").
    let before = last_seq(&w).await;
    let (_, detail) = w.get(&auditor, &format!("/api/runs/{run}")).await;
    assert!(detail["issues"].as_array().unwrap().iter().any(|i| i["code"] == "VARIANCE" && !i["employee_id"].is_null()), "{detail}");
    let logged = reads(&w, &auditor, before).await;
    assert_eq!(logged.len(), 1, "the issues of a run show pay: {logged:?}");
    assert_eq!(logged[0].0, "run");

    // The audit log itself keeps the amounts of items and advances.
    let bonus = json!({ "category": "bonus", "label": "Spot award", "amount": "750.00", "start_period": "2026-12" });
    let (status, body) = w.post(&hr, &format!("/api/employees/{suresh}/items"), bonus).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let before = last_seq(&w).await;
    let (_, rows) = w.get(&auditor, &format!("/api/audit?action=item&subject={suresh}")).await;
    assert_eq!(rows[0]["details"]["amount"], "750.00", "{rows}");
    let logged = reads(&w, &auditor, before).await;
    assert_eq!(logged.len(), 1, "an amount in the audit log is read like any other: {logged:?}");
    assert_eq!((logged[0].0.as_str(), logged[0].1), ("audit", Some(suresh)));
    // Rows without an amount are no salary read: the log does not grow by looking at sign-ins.
    let before = last_seq(&w).await;
    w.get(&auditor, "/api/audit?action=auth").await;
    assert_eq!(reads(&w, &auditor, before).await, []);

    // Filters that lead to one person: the log names them.
    let before = last_seq(&w).await;
    let (_, one) = w.get(&finance, "/api/employees?q=Suresh%20Pillai&status=all").await;
    assert_eq!(one.as_array().unwrap().len(), 1, "{one}");
    let logged = reads(&w, &finance, before).await;
    assert_eq!((logged.len(), logged[0].1), (1, Some(suresh)), "{logged:?}");
    assert_eq!(logged[0].2["q"], "Suresh Pillai", "{logged:?}");

    // A department of one: its cost, its line in the journal are that person's pay.
    sqlx::query("INSERT INTO departments (id, code, name, name_ar, cost_centre) VALUES ($1, 'ONE', 'One person', 'شخص واحد', 'CC-ONE')")
        .bind(Uuid::now_v7())
        .execute(&w.db)
        .await
        .unwrap();
    sqlx::query("UPDATE employees SET department_id = (SELECT id FROM departments WHERE code = 'ONE') WHERE id = $1")
        .bind(suresh)
        .execute(&w.db)
        .await
        .unwrap();
    for (path, entity) in [("/api/reports/cost?from=2026-11&to=2026-11", "cost"), ("/api/reports/journal?period=2026-11", "journal")] {
        let before = last_seq(&w).await;
        let (status, body) = w.get(&auditor, path).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let logged = reads(&w, &auditor, before).await;
        assert_eq!((logged.len(), logged.first().map(|l| l.0.as_str())), (1, Some(entity)), "{path}: {logged:?}");
    }
    w.end().await;
}

#[tokio::test]
async fn what_the_bank_would_answer_is_a_salary_read_too() {
    let w = World::demo().await;
    let finance = w.person(OMAR).await;
    let run = w.run_of("2026-12").await;
    w.approve(&w.person(ROHAN).await, &finance, run).await;
    let (_, files) = w.post(&finance, &format!("/api/runs/{run}/wps"), json!({})).await;
    let before = last_seq(&w).await;
    let path = format!("/api/wps/{}/simulate", files[0]["id"].as_str().unwrap());
    let (status, body) = w.post(&finance, &path, json!({ "value_date": "2026-12-30" })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(reads(&w, &finance, before).await.len(), 1, "the answer lists every salary of the file");
    w.end().await;
}

#[tokio::test]
async fn finance_and_auditors_see_account_numbers_masked_everywhere() {
    let w = World::demo().await;
    let (hr, finance, auditor) = (w.person(ROHAN).await, w.person(OMAR).await, w.person(DANIEL).await);
    let suresh = w.employee("Suresh Pillai").await;
    // An account number with a typing mistake: the run reports it.
    let wrong = "AE080331234567890123456";
    sqlx::query("UPDATE bank_accounts SET iban = $2 WHERE employee_id = $1").bind(suresh).bind(wrong).execute(&w.db).await.unwrap();
    let run = w.run_of("2026-12").await;
    w.post(&hr, &format!("/api/runs/{run}/calculate"), json!({})).await;
    for who in [&finance, &auditor] {
        let (_, detail) = w.get(who, &format!("/api/runs/{run}")).await;
        let issue = detail["issues"].as_array().unwrap().iter().find(|i| i["code"] == "INVALID_IBAN").expect("the wrong IBAN is found");
        assert!(!issue["message"].to_string().contains(wrong), "{issue}");
        assert!(issue["message"]["en"].as_str().unwrap().contains("3456"), "enough to recognise it: {issue}");
        let (_, person) = w.get(who, &format!("/api/employees/{suresh}")).await;
        assert!(person["bank"]["iban"].as_str().unwrap().contains("••••"), "{person}");
    }
    // The letter to the bank names the whole account: for the owner and HR only.
    let priya = w.person(PRIYA).await;
    let letter = document(&w, &priya, json!({ "kind": "salary_transfer_letter" })).await;
    for (who, status) in
        [(&priya, StatusCode::OK), (&hr, StatusCode::OK), (&finance, StatusCode::NOT_FOUND), (&auditor, StatusCode::NOT_FOUND)]
    {
        assert_eq!(w.fetch(who, &format!("/api/documents/{letter}")).await.status(), status, "{}", who.email);
    }
    w.end().await;
}

/// What each role gets from every endpoint that reads. The table is checked against the API description, so a new
/// endpoint cannot be forgotten here.
#[tokio::test]
async fn who_may_read_what() {
    let w = World::demo().await;
    let people = [
        w.person(AISHA).await,
        w.person(OMAR).await,
        w.person(DANIEL).await,
        w.person(PRIYA).await,
        w.user("plain.employee@qandeel.demo", &["employee"], Some("QEF1009")).await,
    ];
    let suresh = w.employee("Suresh Pillai").await;
    let run = w.run_of("2026-11").await;
    let slip: Uuid = sqlx::query_scalar("SELECT id FROM payslips WHERE run_id = $1 AND employee_id = $2")
        .bind(run)
        .bind(suresh)
        .fetch_one(&w.db)
        .await
        .unwrap();
    let file: Uuid =
        sqlx::query_scalar("SELECT id FROM wps_files WHERE run_id = $1 AND current LIMIT 1").bind(run).fetch_one(&w.db).await.unwrap();
    let paper = document(&w, &people[0], json!({ "kind": "payslip", "employee_id": suresh, "payslip_id": slip })).await;
    let job: Uuid = sqlx::query_scalar("SELECT id FROM jobs ORDER BY created_at DESC LIMIT 1").fetch_one(&w.db).await.unwrap();
    // 200, 403 or 404 for: HR, finance, auditor, a team lead who is an employee, an employee.
    let staff = [200, 200, 200, 403, 403];
    let hidden = [200, 200, 200, 404, 404];
    let anybody = [200; 5];
    let table: Vec<(&str, String, [u16; 5])> = vec![
        ("/api/health", "/api/health".into(), anybody),
        ("/api/rules", "/api/rules".into(), anybody),
        ("/api/me", "/api/me".into(), anybody),
        ("/api/me/payslips", "/api/me/payslips".into(), anybody),
        ("/api/me/documents", "/api/me/documents".into(), anybody),
        ("/api/me/leave/balance", "/api/me/leave/balance".into(), [200, 200, 404, 200, 200]),
        ("/api/holidays", "/api/holidays".into(), anybody),
        ("/api/leave", "/api/leave".into(), anybody),
        ("/api/dashboard", "/api/dashboard".into(), staff),
        ("/api/organisation", "/api/organisation".into(), staff),
        ("/api/corrections", "/api/corrections".into(), staff),
        ("/api/employees", "/api/employees".into(), staff),
        ("/api/employees/{id}", format!("/api/employees/{suresh}"), hidden),
        // Suresh is in Priya's team: she sees his leave, and nothing of his pay.
        ("/api/employees/{id}/leave/balance", format!("/api/employees/{suresh}/leave/balance"), [200, 200, 200, 200, 404]),
        ("/api/runs", "/api/runs".into(), staff),
        ("/api/runs/{id}", format!("/api/runs/{run}"), staff),
        ("/api/runs/{id}/payslips", format!("/api/runs/{run}/payslips"), staff),
        ("/api/payslips/{id}", format!("/api/payslips/{slip}"), hidden),
        ("/api/documents/{id}", format!("/api/documents/{paper}"), hidden),
        ("/api/jobs/{id}", format!("/api/jobs/{job}"), [200, 404, 404, 404, 404]),
        ("/api/wps/{id}/download", format!("/api/wps/{file}/download"), staff),
        ("/api/imports", "/api/imports".into(), [200, 403, 200, 403, 403]),
        ("/api/audit", "/api/audit".into(), staff),
        ("/api/audit/verify", "/api/audit/verify".into(), staff),
        ("/api/reports/register", "/api/reports/register?period=2026-11".into(), staff),
        ("/api/reports/cost", "/api/reports/cost?from=2026-11&to=2026-11".into(), staff),
        ("/api/reports/provisions", "/api/reports/provisions?period=2026-11".into(), staff),
        ("/api/reports/journal", "/api/reports/journal?period=2026-11".into(), staff),
        ("/api/reports/wps-compliance", "/api/reports/wps-compliance".into(), staff),
    ];
    let described = described(&w, |method| method == "get").await;
    let mut tried: Vec<String> = table.iter().map(|(route, ..)| format!("get {route}")).collect();
    tried.sort();
    assert_eq!(tried, described, "every reading endpoint is in the table");
    for (_, path, expected) in &table {
        for (who, status) in people.iter().zip(expected) {
            let got = w.fetch(who, path).await.status().as_u16();
            assert_eq!(got, *status, "{} reads {path}", who.email);
        }
        let open = matches!(path.as_str(), "/api/health" | "/api/rules");
        let (status, _) = w.call(None, Method::GET, path, None).await;
        assert_eq!(status, if open { StatusCode::OK } else { StatusCode::UNAUTHORIZED }, "nobody reads {path}");
    }
    w.end().await;
}

/// "get /api/…" of every endpoint in the API description whose method passes, sorted.
async fn described(w: &World, wanted: impl Fn(&str) -> bool) -> Vec<String> {
    let (_, doc) = w.call(None, Method::GET, "/api/openapi.json", None).await;
    let mut all: Vec<String> = Vec::new();
    for (path, operations) in doc["paths"].as_object().unwrap() {
        all.extend(operations.as_object().unwrap().keys().filter(|m| wanted(m)).map(|m| format!("{m} {path}")));
    }
    all.sort();
    all
}

/// Every endpoint that changes something, with a body that would be accepted from the right person.
#[tokio::test]
async fn the_auditor_and_an_employee_change_nothing() {
    let w = World::demo().await;
    let auditor = w.person(DANIEL).await;
    let employee = w.user("plain.employee@qandeel.demo", &["employee"], Some("QEF1009")).await;
    let suresh = w.employee("Suresh Pillai").await;
    let (open, locked) = (w.run_of("2026-12").await, w.run_of("2026-11").await);
    let hr = w.person(ROHAN).await;
    w.post(&hr, &format!("/api/runs/{open}/calculate"), json!({})).await;
    let one = |sql: &'static str| {
        let db = w.db.clone();
        async move { sqlx::query_scalar::<_, Uuid>(sql).fetch_one(&db).await.unwrap() }
    };
    let file = one("SELECT id FROM wps_files WHERE current LIMIT 1").await;
    let issue = one("SELECT id FROM run_issues WHERE severity = 'warning' LIMIT 1").await;
    let correction = one("SELECT id FROM corrections WHERE settled_run_id IS NULL AND closed_at IS NULL LIMIT 1").await;
    // Of somebody else: their own they may cancel.
    let pending = one("SELECT l.id FROM leave_requests l JOIN employees e ON e.id = l.employee_id
                        WHERE l.status = 'pending' AND e.employee_no <> 'QEF1009' LIMIT 1")
    .await;
    let approved = one("SELECT l.id FROM leave_requests l JOIN employees e ON e.id = l.employee_id
                         WHERE l.status = 'approved' AND e.employee_no <> 'QEF1009' LIMIT 1")
    .await;
    let (branch, department) = (one("SELECT id FROM branches LIMIT 1").await, one("SELECT id FROM departments LIMIT 1").await);
    let (entry, item, advance) = (
        one("SELECT id FROM time_entries LIMIT 1").await,
        one("SELECT id FROM pay_items LIMIT 1").await,
        one("SELECT id FROM advances LIMIT 1").await,
    );
    let contract = json!({ "effective_from": "2027-01-01", "basic": "9000", "housing": "0", "transport": "0", "other": "0" });
    let note = json!({ "note": "A long enough note for this" });
    let new_employee = json!({
        "name": "New Person", "name_ar": "شخص جديد", "email": "new@qandeel.demo", "phone": "+971505550199", "nationality": "IN",
        "gender": "female", "birth_date": "1994-07-21", "branch_id": branch, "department_id": department, "manager_id": null,
        "job_title": "Coordinator", "job_title_ar": "منسقة", "person_id": "10987654321098", "labour_card_no": "998877665",
        "emirates_id": ratib_engine::ids::emirates_id(1994, 7_654_321), "join_date": "2027-01-01", "contract": contract,
        "bank": { "bank_name": "Mangrove Bank", "iban": "AE070331234567890123456", "routing_code": "806110103" }
    });
    let holiday =
        json!({ "holiday": { "day": "2027-05-05", "name": { "en": "Extra day", "ar": "يوم إضافي" }, "hijri": false, "confirmed": true } });
    // (method, route in the description, address, body, what an employee gets). The auditor gets 403 or 404 everywhere.
    let table: Vec<(&str, &str, String, Value, u16)> = vec![
        ("post", "/api/runs", "/api/runs".into(), json!({ "period": "2027-01" }), 403),
        ("post", "/api/runs/{id}/calculate", format!("/api/runs/{open}/calculate"), json!({}), 403),
        (
            "post",
            "/api/runs/{id}/acknowledge",
            format!("/api/runs/{open}/acknowledge"),
            json!({ "issues": [issue], "reason": "Checked" }),
            403,
        ),
        (
            "post",
            "/api/runs/{id}/issues/{issue}/acknowledge",
            format!("/api/runs/{open}/issues/{issue}/acknowledge"),
            json!({ "reason": "Checked" }),
            403,
        ),
        ("post", "/api/runs/{id}/submit", format!("/api/runs/{open}/submit"), json!({}), 403),
        ("post", "/api/runs/{id}/approve", format!("/api/runs/{open}/approve"), json!({}), 403),
        ("post", "/api/runs/{id}/return", format!("/api/runs/{open}/return"), note.clone(), 403),
        ("post", "/api/runs/{id}/reopen", format!("/api/runs/{locked}/reopen"), note.clone(), 403),
        ("post", "/api/runs/{id}/wps", format!("/api/runs/{locked}/wps"), json!({}), 403),
        ("post", "/api/runs/{id}/wps/repay", format!("/api/runs/{locked}/wps/repay"), json!({}), 403),
        ("post", "/api/runs/{id}/paid", format!("/api/runs/{locked}/paid"), json!({}), 403),
        ("post", "/api/runs/{id}/lock", format!("/api/runs/{locked}/lock"), json!({}), 403),
        ("post", "/api/corrections/{id}/close", format!("/api/corrections/{correction}/close"), note.clone(), 403),
        ("post", "/api/wps/{id}/simulate", format!("/api/wps/{file}/simulate"), json!({ "value_date": "2026-12-30" }), 403),
        ("post", "/api/wps/{id}/confirmation", format!("/api/wps/{file}/confirmation"), json!({ "content": "person_id" }), 403),
        (
            "post",
            "/api/imports",
            "/api/imports".into(),
            json!({ "kind": "time", "file_name": "a.csv", "content": "employee_no,date,kind,hours,note\n" }),
            403,
        ),
        ("post", "/api/employees", "/api/employees".into(), new_employee, 403),
        ("post", "/api/employees/{id}/contracts", format!("/api/employees/{suresh}/contracts"), contract, 403),
        (
            "post",
            "/api/employees/{id}/exit",
            format!("/api/employees/{suresh}/exit"),
            json!({ "last_day": "2027-02-28", "reason": "Resignation" }),
            403,
        ),
        (
            "post",
            "/api/employees/{id}/time",
            format!("/api/employees/{suresh}/time"),
            json!({ "date": "2026-12-21", "kind": "overtime", "hours": "1" }),
            403,
        ),
        (
            "post",
            "/api/employees/{id}/items",
            format!("/api/employees/{suresh}/items"),
            json!({ "category": "bonus", "label": "Bonus", "amount": "1", "start_period": "2026-12" }),
            403,
        ),
        (
            "post",
            "/api/employees/{id}/advances",
            format!("/api/employees/{suresh}/advances"),
            json!({ "principal": "500", "instalment": "100", "first_period": "2027-01", "granted_on": "2026-12-20" }),
            403,
        ),
        (
            "post",
            "/api/employees/{id}/leave",
            format!("/api/employees/{suresh}/leave"),
            json!({ "kind": "annual", "start_date": "2026-12-21", "end_date": "2026-12-21" }),
            403,
        ),
        (
            "put",
            "/api/employees/{id}/bank",
            format!("/api/employees/{suresh}/bank"),
            json!({ "bank_name": "Mangrove Bank", "iban": "AE070331234567890123456", "routing_code": "806110103" }),
            403,
        ),
        ("delete", "/api/employees/{id}/exit", format!("/api/employees/{suresh}/exit"), Value::Null, 403),
        ("delete", "/api/employees/{id}/time/{entry}", format!("/api/employees/{suresh}/time/{entry}"), Value::Null, 403),
        ("delete", "/api/employees/{id}/items/{item}", format!("/api/employees/{suresh}/items/{item}"), Value::Null, 403),
        ("delete", "/api/employees/{id}/advances/{advance}", format!("/api/employees/{suresh}/advances/{advance}"), Value::Null, 403),
        ("post", "/api/leave/{id}/decision", format!("/api/leave/{pending}/decision"), json!({ "approve": true }), 403),
        ("post", "/api/leave/{id}/withdraw", format!("/api/leave/{approved}/withdraw"), note, 403),
        ("put", "/api/holidays", "/api/holidays".into(), holiday, 403),
        ("delete", "/api/holidays/{day}", "/api/holidays/2027-01-01".into(), Value::Null, 403),
        // An employee has these for themselves; the auditor is on nobody's payroll.
        ("post", "/api/documents", "/api/documents".into(), json!({ "kind": "salary_certificate", "employee_id": suresh }), 404),
        (
            "post",
            "/api/me/leave",
            "/api/me/leave".into(),
            json!({ "kind": "annual", "start_date": "2027-03-01", "end_date": "2027-03-02" }),
            201,
        ),
        ("post", "/api/me/leave/{id}/cancel", format!("/api/me/leave/{pending}/cancel"), json!({}), 404),
    ];
    // Signing in and out changes nobody's data, and the estimate only reads.
    let elsewhere =
        ["post /api/auth/demo", "post /api/auth/login", "post /api/auth/logout", "post /api/auth/refresh", "post /api/eos/estimate"];
    let mut tried: Vec<String> = table.iter().map(|(method, route, ..)| format!("{method} {route}")).collect();
    tried.extend(elsewhere.map(str::to_owned));
    tried.sort();
    assert_eq!(tried, described(&w, |method| method != "get").await, "every changing endpoint is in the table");
    for (method, _, path, body, for_employee) in &table {
        let method = Method::from_bytes(method.to_uppercase().as_bytes()).unwrap();
        let body = Some(body.clone()).filter(|b| !b.is_null());
        let (status, answer) = w.call(Some(&auditor), method.clone(), path, body.clone()).await;
        assert!(matches!(status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND), "the auditor, {method} {path}: {status} {answer}");
        let (status, answer) = w.call(Some(&employee), method.clone(), path, body.clone()).await;
        assert_eq!(status.as_u16(), *for_employee, "an employee, {method} {path}: {answer}");
        let (status, _) = w.call(None, method.clone(), path, body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "nobody, {method} {path}");
    }
    let changed: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE actor_id = $1 AND action NOT LIKE 'auth.%'")
        .bind(auditor.id)
        .fetch_one(&w.db)
        .await
        .unwrap();
    assert_eq!(changed, 0, "nothing in the log from the auditor");
    w.end().await;
}

#[tokio::test]
async fn a_pdf_of_a_draft_does_not_stop_the_next_calculation() {
    let w = World::demo().await;
    let hr = w.person(ROHAN).await;
    let run = w.run_of("2026-12").await;
    w.prepare(&hr, run).await;
    let suresh = w.employee("Suresh Pillai").await;
    let slip: Uuid = sqlx::query_scalar("SELECT id FROM payslips WHERE run_id = $1 AND employee_id = $2")
        .bind(run)
        .bind(suresh)
        .fetch_one(&w.db)
        .await
        .unwrap();
    let draft = document(&w, &hr, json!({ "kind": "payslip", "employee_id": suresh, "payslip_id": slip })).await;
    let bonus = json!({ "category": "bonus", "label": "Spot award", "amount": "750.00", "start_period": "2026-12" });
    let (status, body) = w.post(&hr, &format!("/api/employees/{suresh}/items"), bonus).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (status, body) = w.post(&hr, &format!("/api/runs/{run}/calculate"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(w.fetch(&hr, &format!("/api/documents/{draft}")).await.status(), StatusCode::OK, "the old PDF is still there");
    w.end().await;
}
