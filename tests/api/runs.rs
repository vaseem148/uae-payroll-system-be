use crate::support::*;
use reqwest::StatusCode;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde_json::{Value, json};
use uuid::Uuid;

fn lines<'a>(slip: &'a Value, code: &str) -> Vec<&'a Value> {
    slip["payslip"]["lines"].as_array().unwrap().iter().filter(|l| l["code"] == code).collect()
}

fn total(slip: &Value, code: &str) -> Decimal {
    lines(slip, code).iter().map(|l| money(&l["amount"])).sum()
}

async fn payslip_of(w: &World, who: &Person, run: Uuid, name: &str) -> Value {
    let employee = w.employee(name).await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM payslips WHERE run_id = $1 AND employee_id = $2")
        .bind(run)
        .bind(employee)
        .fetch_one(&w.db)
        .await
        .unwrap_or_else(|_| panic!("no payslip of {name}"));
    let (status, slip) = w.get(who, &format!("/api/payslips/{id}")).await;
    assert_eq!(status, StatusCode::OK, "{slip}");
    slip
}

#[tokio::test]
async fn calculating_twice_changes_nothing() {
    let w = World::demo().await;
    let hr = w.person(AISHA).await;
    let run = w.run_of("2026-12").await;
    let (status, first) = w.post(&hr, &format!("/api/runs/{run}/calculate"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["changed"], true);
    let before: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id, inputs_hash FROM payslips WHERE run_id = $1 ORDER BY id").bind(run).fetch_all(&w.db).await.unwrap();
    let (_, second) = w.post(&hr, &format!("/api/runs/{run}/calculate"), json!({})).await;
    assert_eq!(second["changed"], false);
    assert_eq!(second["net"], first["net"]);
    let after: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id, inputs_hash FROM payslips WHERE run_id = $1 ORDER BY id").bind(run).fetch_all(&w.db).await.unwrap();
    assert_eq!(before, after, "the same payslips, not new ones");
    let (_, detail) = w.get(&hr, &format!("/api/runs/{run}")).await;
    assert_eq!(detail["run"]["calculations"], 1);
    assert_eq!(detail["run"]["status"], "calculated");
    w.end().await;
}

#[tokio::test]
async fn december_pays_the_hard_cases_right() {
    let w = World::demo().await;
    let hr = w.person(AISHA).await;
    let run = w.run_of("2026-12").await;
    w.post(&hr, &format!("/api/runs/{run}/calculate"), json!({})).await;

    // Joined on 14 December: 18 days of 31.
    let kristine = payslip_of(&w, &hr, run, "Kristine Bautista").await;
    assert_eq!(kristine["payslip"]["days"]["employed"], 18);
    assert_eq!(total(&kristine, "basic"), dec!(2612.90), "4,500 × 18 / 31");

    // Leaves on 18 December after seven years: gratuity and the leave not taken.
    let suresh = payslip_of(&w, &hr, run, "Suresh Pillai").await;
    assert!(total(&suresh, "gratuity") > dec!(10000), "{}", total(&suresh, "gratuity"));
    assert!(!lines(&suresh, "leave_encashment").is_empty() || suresh["payslip"]["issues"].to_string().contains("FINAL_SETTLEMENT"));

    // Worked on National Day: the holiday premium, and more overtime in a day than the law allows.
    let bilal = payslip_of(&w, &hr, run, "Bilal Qureshi").await;
    assert!(total(&bilal, "public_holiday_work") > Decimal::ZERO);
    assert!(bilal["payslip"]["issues"].as_array().unwrap().iter().any(|i| i["code"] == "OVERTIME_LIMIT"));

    // Sick since 16 November: the fifteen days at full pay are used, December pays half.
    let ahmed = payslip_of(&w, &hr, run, "Ahmed Fahmy").await;
    assert!(total(&ahmed, "sick_half_pay") < Decimal::ZERO);

    // The advance of 6,000 asks for 2,000 a month, but repayments may take at most 20% of the wage:
    // 20% × (4,600 + 1,600 + 500) = 1,340. The rest waits for the months after, with a warning.
    let paolo = payslip_of(&w, &hr, run, "Paolo Reyes").await;
    assert_eq!(total(&paolo, "advance"), dec!(1340));
    assert!(
        paolo["payslip"]["issues"].as_array().unwrap().iter().any(|i| i["code"] == "DEDUCTIONS_CAPPED"),
        "{}",
        paolo["payslip"]["issues"]
    );

    // A national pays into the pension, and the employer too.
    let saeed = payslip_of(&w, &hr, run, "Saeed Al Mazrouei").await;
    assert!(total(&saeed, "pension_employee") > Decimal::ZERO);
    assert!(total(&saeed, "pension_employer") > total(&saeed, "pension_employee"));

    // Every number explains itself, down to the rule it comes from.
    let basic = lines(&saeed, "basic")[0];
    assert!(basic["explain"]["formula"]["en"].as_str().is_some_and(|f| !f.is_empty()), "{basic}");
    w.end().await;
}

#[tokio::test]
async fn a_raise_back_dated_into_a_locked_month_is_paid_as_a_difference() {
    let w = World::demo().await;
    let hr = w.person(AISHA).await;
    let finance = w.person(OMAR).await;
    let run = w.run_of("2026-12").await;
    w.post(&hr, &format!("/api/runs/{run}/calculate"), json!({})).await;
    let rahul = payslip_of(&w, &hr, run, "Rahul Menon").await;
    let retro_basic = lines(&rahul, "retro_basic");
    assert_eq!(retro_basic.len(), 1, "{}", rahul["payslip"]["lines"]);
    assert_eq!(money(&retro_basic[0]["amount"]), dec!(1500), "15,500 − 14,000 for November");
    assert_eq!(retro_basic[0]["source_id"], "2026-11:basic");
    assert_eq!(total(&rahul, "retro_housing"), dec!(600));
    assert_eq!(total(&rahul, "basic"), dec!(15500));
    // November itself stays as it was.
    let november = w.run_of("2026-11").await;
    let old = payslip_of(&w, &hr, november, "Rahul Menon").await;
    assert_eq!(total(&old, "basic"), dec!(14000));

    // Once December is locked, the correction is settled and the next month does not pay it again.
    w.approve(&w.person(ROHAN).await, &finance, run).await;
    w.pay_and_lock(&finance, run).await;
    let open: i64 = sqlx::query_scalar("SELECT count(*) FROM corrections WHERE settled_run_id IS NULL").fetch_one(&w.db).await.unwrap();
    assert_eq!(open, 0);
    w.end().await;
}

#[tokio::test]
async fn whoever_prepared_a_run_cannot_approve_it() {
    let w = World::demo().await;
    // One person with both roles: allowed to prepare and to approve, but never the same run.
    let both = w.user("hr.and.finance@qandeel.demo", &["hr", "finance"], None).await;
    let run = w.run_of("2026-12").await;
    w.prepare(&both, run).await;
    let (status, body) = w.post(&both, &format!("/api/runs/{run}/submit"), json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = w.post(&both, &format!("/api/runs/{run}/approve"), json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "maker_checker");
    // HR cannot approve at all, the auditor cannot change anything.
    let (status, _) = w.post(&w.person(AISHA).await, &format!("/api/runs/{run}/approve"), json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = w.post(&w.person(DANIEL).await, &format!("/api/runs/{run}/return"), json!({ "note": "no" })).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // The database holds the rule too, for whoever writes SQL by hand.
    let refused =
        sqlx::query("UPDATE payroll_runs SET status = 'approved', approved_by = submitted_by WHERE id = $1").bind(run).execute(&w.db).await;
    let error = refused.unwrap_err().to_string();
    assert!(error.contains("approver_is_someone_else"), "{error}");
    let (status, _) = w.post(&w.person(LAYLA).await, &format!("/api/runs/{run}/approve"), json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(w.status(run).await, "approved");
    w.end().await;
}

#[tokio::test]
async fn two_approvals_at_the_same_moment_approve_once() {
    let w = World::demo().await;
    let hr = w.person(AISHA).await;
    let run = w.run_of("2026-12").await;
    w.prepare(&hr, run).await;
    w.post(&hr, &format!("/api/runs/{run}/submit"), json!({})).await;
    let (omar, layla) = (w.person(OMAR).await, w.person(LAYLA).await);
    let path = format!("/api/runs/{run}/approve");
    let (a, b) = tokio::join!(w.post(&omar, &path, json!({})), w.post(&layla, &path, json!({})));
    let mut statuses = vec![a.0, b.0];
    statuses.sort();
    assert_eq!(statuses, vec![StatusCode::NO_CONTENT, StatusCode::CONFLICT]);
    let approvals: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE action = 'run.approve' AND entity_id = $1")
        .bind(run.to_string())
        .fetch_one(&w.db)
        .await
        .unwrap();
    assert_eq!(approvals, 1);
    w.end().await;
}

#[tokio::test]
async fn errors_block_the_run_and_warnings_need_a_reason() {
    let w = World::demo().await;
    let hr = w.person(AISHA).await;
    let run = w.run_of("2026-12").await;
    let paolo = w.employee("Paolo Reyes").await;
    sqlx::query("DELETE FROM bank_accounts WHERE employee_id = $1").bind(paolo).execute(&w.db).await.unwrap();
    let (_, outcome) = w.post(&hr, &format!("/api/runs/{run}/calculate"), json!({})).await;
    assert_eq!(outcome["errors"], 1, "{outcome}");
    let (status, body) = w.post(&hr, &format!("/api/runs/{run}/submit"), json!({})).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("blocking")));
    let error: Uuid = sqlx::query_scalar("SELECT id FROM run_issues WHERE run_id = $1 AND code = 'NO_BANK_ACCOUNT'")
        .bind(run)
        .fetch_one(&w.db)
        .await
        .unwrap();
    let (status, body) = w.post(&hr, &format!("/api/runs/{run}/issues/{error}/acknowledge"), json!({ "reason": "later" })).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("blocking")));

    // Fixed: the error goes, the warnings stay until somebody gives a reason.
    sqlx::query("INSERT INTO bank_accounts (employee_id, bank_name, iban, routing_code) VALUES ($1, 'Saffron Bank', $2, '808110101')")
        .bind(paolo)
        .bind(ratib_engine::ids::iban_ae("081", "0000000012345678").unwrap())
        .execute(&w.db)
        .await
        .unwrap();
    let (_, outcome) = w.post(&hr, &format!("/api/runs/{run}/calculate"), json!({})).await;
    assert_eq!(outcome["errors"], 0, "{outcome}");
    assert!(outcome["warnings"].as_i64().unwrap() > 0);
    let (status, body) = w.post(&hr, &format!("/api/runs/{run}/submit"), json!({})).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("unacknowledged")));
    let (status, body) = w.post(&hr, &format!("/api/runs/{run}/issues/{}/acknowledge", Uuid::nil()), json!({ "reason": "  " })).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    w.prepare(&hr, run).await;
    let (status, _) = w.post(&hr, &format!("/api/runs/{run}/submit"), json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    w.end().await;
}

#[tokio::test]
async fn a_change_after_calculating_makes_the_run_stale() {
    let w = World::demo().await;
    let hr = w.person(AISHA).await;
    let run = w.run_of("2026-12").await;
    w.prepare(&hr, run).await;
    let bilal = w.employee("Bilal Qureshi").await;
    let (status, body) =
        w.post(&hr, &format!("/api/employees/{bilal}/time"), json!({ "date": "2026-12-21", "kind": "overtime", "hours": "1.5" })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (_, detail) = w.get(&hr, &format!("/api/runs/{run}")).await;
    assert_eq!(detail["run"]["stale"], true);
    let (status, body) = w.post(&hr, &format!("/api/runs/{run}/submit"), json!({})).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("stale")));
    let (_, outcome) = w.post(&hr, &format!("/api/runs/{run}/calculate"), json!({})).await;
    assert_eq!(outcome["changed"], true);
    assert_eq!(outcome["recalculated"], 1, "only Bilal's payslip is calculated again");
    w.prepare(&hr, run).await;
    let (status, _) = w.post(&hr, &format!("/api/runs/{run}/submit"), json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    // In review, inputs of the month wait for the approver to send the run back.
    let (status, body) = w.post(&hr, &format!("/api/runs/{run}/calculate"), json!({})).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("in_review")));
    let (status, _) = w.post(&w.person(OMAR).await, &format!("/api/runs/{run}/return"), json!({ "note": "Check Bilal's hours" })).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, detail) = w.get(&hr, &format!("/api/runs/{run}")).await;
    assert_eq!(detail["run"]["status"], "calculated");
    assert_eq!(detail["returned_note"], "Check Bilal's hours");
    w.end().await;
}

#[tokio::test]
async fn a_locked_run_never_changes() {
    let w = World::demo().await;
    let hr = w.person(AISHA).await;
    let november = w.run_of("2026-11").await;
    assert_eq!(w.status(november).await, "locked");
    let (status, body) = w.post(&hr, &format!("/api/runs/{november}/calculate"), json!({})).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::LOCKED, Some("locked")));
    for sql in [
        "UPDATE payroll_runs SET net = 0 WHERE id = $1",
        "UPDATE payroll_runs SET status = 'paid' WHERE id = $1",
        "DELETE FROM payslips WHERE run_id = $1",
        "UPDATE payslip_lines SET amount = amount + 1 WHERE payslip_id IN (SELECT id FROM payslips WHERE run_id = $1)",
        "UPDATE run_issues SET ack_reason = 'changed' WHERE run_id = $1",
        "UPDATE wps_files SET total = 0 WHERE run_id = $1",
    ] {
        let refused = sqlx::query(sql).bind(november).execute(&w.db).await;
        let error = refused.expect_err(sql).to_string();
        assert!(error.contains("locked"), "{sql}: {error}");
    }
    // A change to a locked month is a correction for the next run, not a change of the old one.
    let bilal = w.employee("Bilal Qureshi").await;
    let (status, _) =
        w.post(&hr, &format!("/api/employees/{bilal}/time"), json!({ "date": "2026-11-12", "kind": "overtime", "hours": "2" })).await;
    assert_eq!(status, StatusCode::CREATED);
    let corrections: i64 =
        sqlx::query_scalar("SELECT count(*) FROM corrections WHERE employee_id = $1 AND period = '2026-11-01' AND settled_run_id IS NULL")
            .bind(bilal)
            .fetch_one(&w.db)
            .await
            .unwrap();
    assert_eq!(corrections, 1);
    let run = w.run_of("2026-12").await;
    w.post(&hr, &format!("/api/runs/{run}/calculate"), json!({})).await;
    let slip = payslip_of(&w, &hr, run, "Bilal Qureshi").await;
    assert!(total(&slip, "retro_overtime") > Decimal::ZERO, "{}", slip["payslip"]["lines"]);
    w.end().await;
}

#[tokio::test]
async fn months_follow_each_other() {
    let w = World::demo().await;
    let hr = w.person(AISHA).await;
    let (status, body) = w.post(&hr, "/api/runs", json!({ "period": "2027-01" })).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("previous_open")));
    let (status, body) = w.post(&hr, "/api/runs", json!({ "period": "2026-12" })).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("run_exists")));
    let (status, runs) = w.get(&hr, "/api/runs").await;
    assert_eq!(status, StatusCode::OK);
    let runs = runs.as_array().unwrap();
    assert_eq!(runs.len(), 15, "fourteen months of history and December");
    assert_eq!(runs.iter().filter(|r| r["status"] == "locked").count(), 14);
    w.end().await;
}

#[tokio::test]
async fn employees_see_a_payslip_once_it_is_approved() {
    let w = World::demo().await;
    let hr = w.person(AISHA).await;
    let priya = w.person(PRIYA).await;
    let run = w.run_of("2026-12").await;
    w.prepare(&hr, run).await;
    let (_, mine) = w.get(&priya, "/api/me/payslips").await;
    assert_eq!(mine.as_array().unwrap().len(), 14, "the history, not December yet");
    let december: Uuid = sqlx::query_scalar("SELECT id FROM payslips WHERE run_id = $1 AND employee_id = $2")
        .bind(run)
        .bind(priya.employee_id.unwrap())
        .fetch_one(&w.db)
        .await
        .unwrap();
    let (status, _) = w.get(&priya, &format!("/api/payslips/{december}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    w.post(&hr, &format!("/api/runs/{run}/submit"), json!({})).await;
    w.post(&w.person(OMAR).await, &format!("/api/runs/{run}/approve"), json!({})).await;
    let (status, own) = w.get(&priya, &format!("/api/payslips/{december}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(own["employee"]["name"]["en"], "Priya Nair");
    // Somebody else's payslip stays hidden, whatever its status.
    let other: Uuid = sqlx::query_scalar("SELECT id FROM payslips WHERE run_id = $1 AND employee_id <> $2 LIMIT 1")
        .bind(run)
        .bind(priya.employee_id.unwrap())
        .fetch_one(&w.db)
        .await
        .unwrap();
    let (status, _) = w.get(&priya, &format!("/api/payslips/{other}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = w.get(&priya, &format!("/api/runs/{run}/payslips")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    w.end().await;
}
