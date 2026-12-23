//! The ways out of each state, and the rules that keep a run honest: reopen, pay rejected salaries again, lock with a
//! note, withdraw a leave, close a correction, maker-checker for whoever changed the inputs, own pay, double posting.

use crate::support::*;
use reqwest::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

/// Approved December, with its salary files built: the files as the API returns them.
async fn approved_with_files(w: &World) -> (Uuid, Person, Vec<Value>) {
    let run = w.run_of("2026-12").await;
    let finance = w.person(OMAR).await;
    w.approve(&w.person(ROHAN).await, &finance, run).await;
    let (status, files) = w.post(&finance, &format!("/api/runs/{run}/wps"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{files}");
    (run, finance, files.as_array().unwrap().clone())
}

/// The bank answers a file: everybody paid on 30 December, except `rejected` person ids.
async fn bank_answers(w: &World, finance: &Person, file: &str, rejected: &[String]) {
    let (status, answer) =
        w.post(finance, &format!("/api/wps/{file}/simulate"), json!({ "value_date": "2026-12-30", "rejected": rejected })).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (status, body) = w.post(finance, &format!("/api/wps/{file}/confirmation"), json!({ "content": answer["content"] })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// Person id of a Dubai employee paid in the run.
async fn one_paid(w: &World, run: Uuid) -> String {
    sqlx::query_scalar(
        "SELECT e.person_id FROM payslips p JOIN employees e ON e.id = p.employee_id JOIN branches b ON b.id = e.branch_id
          WHERE p.run_id = $1 AND b.code = 'DXB' AND p.net > 0 ORDER BY e.employee_no OFFSET 10 LIMIT 1",
    )
    .bind(run)
    .fetch_one(&w.db)
    .await
    .unwrap()
}

#[tokio::test]
async fn finance_reopens_an_approved_run_until_the_bank_confirmed_a_file() {
    let w = World::demo().await;
    let (run, finance, files) = approved_with_files(&w).await;
    let (status, _) = w.post(&w.person(AISHA).await, &format!("/api/runs/{run}/reopen"), json!({ "note": "Wrong overtime" })).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "HR does not take back an approval");
    let (status, body) = w.post(&finance, &format!("/api/runs/{run}/reopen"), json!({ "note": "" })).await;
    assert_eq!((status, body["field"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("note")));
    let (status, body) =
        w.post(&finance, &format!("/api/runs/{run}/reopen"), json!({ "note": "Bilal's overtime of the 9th is wrong" })).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(w.status(run).await, "calculated");
    let current: i64 =
        sqlx::query_scalar("SELECT count(*) FROM wps_files WHERE run_id = $1 AND current").bind(run).fetch_one(&w.db).await.unwrap();
    assert_eq!(current, 0, "the files of the approval are withdrawn");
    assert!(!files.is_empty());
    let (_, detail) = w.get(&finance, &format!("/api/runs/{run}")).await;
    assert_eq!(detail["returned_note"], "Bilal's overtime of the 9th is wrong", "{detail}");

    // Approved again, and once the bank confirmed one file, the run cannot be reopened any more.
    let rohan = w.person(ROHAN).await;
    let (status, body) = w.post(&rohan, &format!("/api/runs/{run}/submit"), json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = w.post(&finance, &format!("/api/runs/{run}/approve"), json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (_, files) = w.post(&finance, &format!("/api/runs/{run}/wps"), json!({})).await;
    let first = files[0]["id"].as_str().unwrap().to_owned();
    bank_answers(&w, &finance, &first, &[]).await;
    let (status, body) = w.post(&finance, &format!("/api/runs/{run}/reopen"), json!({ "note": "Too late now" })).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("bank_confirmed")));
    w.end().await;
}

#[tokio::test]
async fn a_rejected_salary_is_paid_again_before_the_run_is_locked() {
    let w = World::demo().await;
    let (run, finance, files) = approved_with_files(&w).await;
    let bounced = one_paid(&w, run).await;
    for f in &files {
        bank_answers(&w, &finance, f["id"].as_str().unwrap(), std::slice::from_ref(&bounced)).await;
    }
    let (status, body) = w.post(&finance, &format!("/api/runs/{run}/paid"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, detail) = w.get(&finance, &format!("/api/runs/{run}")).await;
    assert_eq!(detail["unpaid"], 1, "{detail}");
    assert_eq!(detail["can"]["repay"], true, "{}", detail["can"]);

    // Not locked while a salary is missing, unless a note says how it was paid.
    let (status, body) = w.post(&finance, &format!("/api/runs/{run}/lock"), json!({})).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("unpaid_salaries")), "{body}");
    let (status, body) = w.post(&finance, &format!("/api/runs/{run}/lock"), json!({ "unpaid_note": "cash" })).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("unpaid_salaries")), "a note of 10 characters or more");

    // HR fixed the account; finance sends the salary again.
    let (status, again) = w.post(&w.person(AISHA).await, &format!("/api/runs/{run}/wps/repay"), json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{again}");
    let (status, again) = w.post(&finance, &format!("/api/runs/{run}/wps/repay"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    let repayment: Vec<&Value> = again.as_array().unwrap().iter().filter(|f| f["purpose"] == "repayment").collect();
    assert_eq!(repayment.len(), 1, "{again}");
    assert_eq!(repayment[0]["records"], 1);
    assert_eq!(repayment[0]["valid"], true, "{}", repayment[0]);
    bank_answers(&w, &finance, repayment[0]["id"].as_str().unwrap(), &[]).await;
    let (status, body) = w.post(&finance, &format!("/api/runs/{run}/wps/repay"), json!({})).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("nothing_to_repay")));

    let (status, body) = w.post(&finance, &format!("/api/runs/{run}/lock"), json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (_, detail) = w.get(&finance, &format!("/api/runs/{run}")).await;
    assert_eq!((detail["run"]["status"].as_str(), detail["unpaid"].as_i64()), (Some("locked"), Some(0)));
    w.end().await;
}

#[tokio::test]
async fn a_salary_paid_outside_the_bank_is_locked_with_a_note() {
    let w = World::demo().await;
    let (run, finance, files) = approved_with_files(&w).await;
    let bounced = one_paid(&w, run).await;
    for f in &files {
        bank_answers(&w, &finance, f["id"].as_str().unwrap(), std::slice::from_ref(&bounced)).await;
    }
    w.post(&finance, &format!("/api/runs/{run}/paid"), json!({})).await;
    let note = "Paid by cheque on 31 December, receipt 1142";
    let (status, body) = w.post(&finance, &format!("/api/runs/{run}/lock"), json!({ "unpaid_note": note })).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (_, detail) = w.get(&finance, &format!("/api/runs/{run}")).await;
    assert_eq!(detail["unpaid_note"], note);
    assert_eq!(detail["unpaid"], 1);
    // Locked: no repayment file any more.
    let (status, _) = w.post(&finance, &format!("/api/runs/{run}/wps/repay"), json!({})).await;
    assert_eq!(status, StatusCode::LOCKED);
    w.end().await;
}

#[tokio::test]
async fn hr_withdraws_an_approved_leave_but_not_their_own() {
    let w = World::demo().await;
    let rohan = w.person(ROHAN).await;
    let aisha = w.person(AISHA).await;
    // Aisha asks for leave in February; Rohan approves it.
    let (status, body) =
        w.post(&aisha, "/api/me/leave", json!({ "kind": "annual", "start_date": "2027-02-08", "end_date": "2027-02-11" })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let id = body["id"].as_str().unwrap().to_owned();
    let (status, body) = w.post(&rohan, &format!("/api/leave/{id}/decision"), json!({ "approve": true })).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

    let (status, body) = w.post(&aisha, &format!("/api/leave/{id}/withdraw"), json!({ "note": "Trip cancelled" })).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::FORBIDDEN, Some("own_request")), "{body}");
    let (status, _) = w.post(&w.person(PRIYA).await, &format!("/api/leave/{id}/withdraw"), json!({ "note": "Trip cancelled" })).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, body) = w.post(&rohan, &format!("/api/leave/{id}/withdraw"), json!({ "note": "ab" })).await;
    assert_eq!((status, body["field"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("note")));
    let (status, body) = w.post(&rohan, &format!("/api/leave/{id}/withdraw"), json!({ "note": "Trip cancelled, she works" })).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, note): (String, String) = sqlx::query_as("SELECT status, decision_note FROM leave_requests WHERE id = $1")
        .bind(Uuid::parse_str(&id).unwrap())
        .fetch_one(&w.db)
        .await
        .unwrap();
    assert_eq!((status.as_str(), note.as_str()), ("cancelled", "Trip cancelled, she works"));
    let (status, body) = w.post(&rohan, &format!("/api/leave/{id}/withdraw"), json!({ "note": "Once more" })).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("not_approved")));
    w.end().await;
}

#[tokio::test]
async fn a_correction_that_no_run_will_pay_is_closed_with_a_note() {
    let w = World::demo().await;
    let rohan = w.person(ROHAN).await;
    let (status, list) = w.get(&rohan, "/api/corrections").await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let rahul = list.as_array().unwrap().iter().find(|c| c["name"]["en"] == "Rahul Menon").expect("Rahul's back-dated promotion").clone();
    assert_eq!(rahul["period"], "2026-11");
    assert_eq!(rahul["payable"], true);
    let id = rahul["id"].as_str().unwrap().to_owned();
    let (status, _) = w.get(&w.person(PRIYA).await, "/api/corrections").await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Rahul himself, as HR, cannot close his own.
    let himself = w.user("rahul.hr@qandeel.demo", &["hr"], Some("QEF1014")).await;
    let (status, body) = w.post(&himself, &format!("/api/corrections/{id}/close"), json!({ "note": "Paid by hand in cash" })).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::FORBIDDEN, Some("own_record")), "{body}");
    let (status, body) = w.post(&rohan, &format!("/api/corrections/{id}/close"), json!({ "note": "short" })).await;
    assert_eq!((status, body["field"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("note")));
    let (status, body) =
        w.post(&rohan, &format!("/api/corrections/{id}/close"), json!({ "note": "Settled outside payroll, voucher 88" })).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) =
        w.post(&rohan, &format!("/api/corrections/{id}/close"), json!({ "note": "Settled outside payroll, voucher 88" })).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("closed")));
    let (_, list) = w.get(&rohan, "/api/corrections").await;
    assert!(list.as_array().unwrap().iter().all(|c| c["id"] != id.as_str()));

    // December no longer pays the difference.
    let run = w.run_of("2026-12").await;
    w.post(&rohan, &format!("/api/runs/{run}/calculate"), json!({})).await;
    let retro: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM payslip_lines l JOIN payslips p ON p.id = l.payslip_id JOIN employees e ON e.id = p.employee_id
          WHERE p.run_id = $1 AND e.name = 'Rahul Menon' AND l.code LIKE 'retro_%'",
    )
    .bind(run)
    .fetch_one(&w.db)
    .await
    .unwrap();
    assert_eq!(retro, 0);
    w.end().await;
}

#[tokio::test]
async fn whoever_changed_the_inputs_of_a_month_cannot_approve_it() {
    let w = World::demo().await;
    let both = w.user("hr.and.finance@qandeel.demo", &["hr", "finance"], None).await;
    let bilal = w.employee("Bilal Qureshi").await;
    let (status, body) =
        w.post(&both, &format!("/api/employees/{bilal}/time"), json!({ "date": "2026-12-21", "kind": "overtime", "hours": "1.5" })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let run = w.run_of("2026-12").await;
    let rohan = w.person(ROHAN).await;
    w.prepare(&rohan, run).await;
    let (status, body) = w.post(&rohan, &format!("/api/runs/{run}/submit"), json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (_, detail) = w.get(&both, &format!("/api/runs/{run}")).await;
    assert_eq!(detail["can"]["approve"], false, "{}", detail["can"]);
    let (status, body) = w.post(&both, &format!("/api/runs/{run}/approve"), json!({})).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::FORBIDDEN, Some("maker_checker")), "{body}");
    let (status, body) = w.post(&w.person(OMAR).await, &format!("/api/runs/{run}/approve"), json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    w.end().await;
}

#[tokio::test]
async fn nobody_changes_their_own_pay() {
    let w = World::demo().await;
    let aisha = w.person(AISHA).await;
    let me = aisha.employee_id.unwrap();
    let item = json!({ "category": "bonus", "label": "My own bonus", "amount": "1000.00", "start_period": "2026-12" });
    let attempts = [
        ("items", item.clone()),
        ("time", json!({ "date": "2026-12-21", "kind": "overtime", "hours": "2" })),
        ("advances", json!({ "principal": "5000", "instalment": "1000", "first_period": "2027-01", "granted_on": "2026-12-20" })),
        ("exit", json!({ "last_day": "2027-01-31", "reason": "Resignation" })),
    ];
    for (what, body) in attempts {
        let (status, answer) = w.post(&aisha, &format!("/api/employees/{me}/{what}"), body).await;
        assert_eq!((status, answer["code"].as_str()), (StatusCode::FORBIDDEN, Some("own_record")), "{what}: {answer}");
    }
    let (status, body) = w.post(&w.person(ROHAN).await, &format!("/api/employees/{me}/items"), item).await;
    assert_eq!(status, StatusCode::CREATED, "another HR person can: {body}");
    w.end().await;
}

#[tokio::test]
async fn the_same_item_or_file_is_posted_once() {
    let w = World::demo().await;
    let rohan = w.person(ROHAN).await;
    let paolo = w.employee("Paolo Reyes").await;
    let item = json!({ "category": "bonus", "label": "Spot award", "amount": "750.00", "start_period": "2026-12" });
    let (status, body) = w.post(&rohan, &format!("/api/employees/{paolo}/items"), item.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (status, body) = w.post(&rohan, &format!("/api/employees/{paolo}/items"), item).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("duplicate")), "{body}");

    // Two clicks at the same moment: one item.
    let twice = json!({ "category": "bonus", "label": "Safety award", "amount": "300.00", "start_period": "2026-12" });
    let path = format!("/api/employees/{paolo}/items");
    let (a, b) = tokio::join!(w.post(&rohan, &path, twice.clone()), w.post(&rohan, &path, twice.clone()));
    let mut statuses = [a.0, b.0];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::CREATED, StatusCode::CONFLICT], "{} / {}", a.1, b.1);

    // The same CSV file twice: the second is refused before it is queued.
    let csv = "employee_no,date,kind,hours,note\nQEF1009,2026-12-21,overtime,2,Late shift\n";
    let file = json!({ "kind": "time", "file_name": "overtime.csv", "content": csv });
    let (status, body) = w.post(&rohan, "/api/imports", file.clone()).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let (status, body) = w.post(&rohan, "/api/imports", file).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("imported_before")), "{body}");
    w.end().await;
}
