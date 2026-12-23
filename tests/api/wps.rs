use crate::support::*;
use reqwest::{StatusCode, header};
use rust_decimal::Decimal;
use serde_json::json;
use uuid::Uuid;

#[tokio::test]
async fn an_approved_run_gets_valid_salary_files_and_is_paid_through_them() {
    let w = World::demo().await;
    let (hr, finance) = (w.person(AISHA).await, w.person(OMAR).await);
    let run = w.run_of("2026-12").await;
    // Not before approval.
    let (status, _) = w.post(&finance, &format!("/api/runs/{run}/wps"), json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    w.approve(&hr, &finance, run).await;
    let (status, files) = w.post(&finance, &format!("/api/runs/{run}/wps"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{files}");
    let files = files.as_array().unwrap();
    assert_eq!(files.len(), 2, "one file per establishment: Dubai and Abu Dhabi");
    let net: Decimal = sqlx::query_scalar("SELECT net FROM payroll_runs WHERE id = $1").bind(run).fetch_one(&w.db).await.unwrap();
    let in_files: Decimal = files.iter().map(|f| money(&f["total"])).sum();
    assert_eq!(in_files, net, "the files pay exactly the net of the run");

    for f in files {
        assert_eq!(f["valid"], true, "{f}");
        let name = f["file_name"].as_str().unwrap();
        assert!(name.starts_with(f["establishment_id"].as_str().unwrap()) && name.ends_with(".SIF"), "{name}");
        let response = w.fetch(&finance, &format!("/api/wps/{}/download", f["id"].as_str().unwrap())).await;
        assert_eq!(response.status(), StatusCode::OK);
        let disposition = response.headers()[header::CONTENT_DISPOSITION].to_str().unwrap().to_owned();
        assert!(disposition.contains(name), "{disposition}");
        let content = response.text().await.unwrap();
        let rows: Vec<&str> = content.lines().collect();
        assert_eq!(rows.iter().filter(|r| r.starts_with("EDR,")).count() as i64, f["records"].as_i64().unwrap());
        assert!(rows.last().unwrap().starts_with("SCR,"), "the control record comes last");
        // EDR, person id, agent routing, IBAN, start, end, days, fixed, variable, days of unpaid leave.
        assert!(rows.iter().filter(|r| r.starts_with("EDR,")).all(|r| r.split(',').count() == 10), "{}", rows[0]);
    }
    // Not paid before the bank answered.
    let (status, body) = w.post(&finance, &format!("/api/runs/{run}/paid"), json!({})).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("unconfirmed")));
    w.pay_and_lock(&finance, run).await;
    assert_eq!(w.status(run).await, "locked");
    let paid: i64 =
        sqlx::query_scalar("SELECT count(*) FROM wps_payments p JOIN wps_files f ON f.id = p.wps_file_id WHERE f.run_id = $1 AND p.paid")
            .bind(run)
            .fetch_one(&w.db)
            .await
            .unwrap();
    assert_eq!(paid, files.iter().map(|f| f["records"].as_i64().unwrap()).sum::<i64>());
    w.end().await;
}

#[tokio::test]
async fn a_file_with_a_bad_field_cannot_be_downloaded() {
    let w = World::demo().await;
    let (hr, finance) = (w.person(AISHA).await, w.person(OMAR).await);
    let run = w.run_of("2026-12").await;
    let bilal = w.employee("Bilal Qureshi").await;
    sqlx::query("UPDATE bank_accounts SET routing_code = '80811' WHERE employee_id = $1").bind(bilal).execute(&w.db).await.unwrap();
    w.approve(&hr, &finance, run).await;
    let (_, files) = w.post(&finance, &format!("/api/runs/{run}/wps"), json!({})).await;
    let dubai = files.as_array().unwrap().iter().find(|f| f["establishment_id"] == "1000000245871").unwrap().clone();
    assert_eq!(dubai["valid"], false);
    let problem = &dubai["problems"][0];
    // The SIF calls the bank's routing code of an employee the agent id.
    assert_eq!(problem["field"], "agent id", "{problem}");
    assert!(problem["message"]["en"].as_str().unwrap().contains("routing code"), "{problem}");
    assert_eq!(problem["value"], "80811");
    let (status, body) = w.get(&finance, &format!("/api/wps/{}/download", dubai["id"].as_str().unwrap())).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("wps_invalid")));
    assert!(!body["problems"].as_array().unwrap().is_empty());
    let (status, body) = w.post(&finance, &format!("/api/runs/{run}/paid"), json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    // Fixed and made again: the new file replaces the old one.
    sqlx::query("UPDATE bank_accounts SET routing_code = '808110101' WHERE employee_id = $1").bind(bilal).execute(&w.db).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(1_100)).await;
    let (_, files) = w.post(&finance, &format!("/api/runs/{run}/wps"), json!({})).await;
    assert!(files.as_array().unwrap().iter().all(|f| f["valid"] == true), "{files}");
    w.end().await;
}

#[tokio::test]
async fn the_bank_answer_has_to_match_the_file() {
    let w = World::demo().await;
    let (hr, finance) = (w.person(AISHA).await, w.person(OMAR).await);
    let run = w.run_of("2026-12").await;
    w.approve(&hr, &finance, run).await;
    let (_, files) = w.post(&finance, &format!("/api/runs/{run}/wps"), json!({})).await;
    let file = files[0]["id"].as_str().unwrap().to_owned();
    let (_, answer) = w.post(&finance, &format!("/api/wps/{file}/simulate"), json!({ "value_date": "2026-12-30" })).await;
    let content = answer["content"].as_str().unwrap();
    // One amount changed, one row missing.
    let mut rows: Vec<String> = content.lines().map(str::to_owned).collect();
    let row = rows.iter().position(|r| r.split(',').count() > 3 && r.chars().next().is_some_and(|c| c.is_ascii_digit())).unwrap();
    let mut cells: Vec<String> = rows[row].split(',').map(str::to_owned).collect();
    let amount = cells.iter().position(|c| c.contains('.')).unwrap();
    cells[amount] = "1.00".into();
    rows[row] = cells.join(",");
    rows.pop();
    let (status, body) = w.post(&finance, &format!("/api/wps/{file}/confirmation"), json!({ "content": rows.join("\n") })).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let fields: Vec<&str> = body["problems"].as_array().unwrap().iter().filter_map(|p| p["field"].as_str()).collect();
    assert!(fields.contains(&"amount") && fields.contains(&"person_id"), "{body}");
    // A mistyped year, and the same salary answered twice.
    let first = content.lines().nth(1).unwrap();
    for (wrong, field) in
        [(content.replace("2026-12-30", "2025-12-30"), "value_date"), (format!("{}\n{first}", content.trim_end()), "person_id")]
    {
        let (status, body) = w.post(&finance, &format!("/api/wps/{file}/confirmation"), json!({ "content": wrong })).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["problems"][0]["field"], field, "{body}");
    }
    // The right answer is taken once.
    let (status, _) = w.post(&finance, &format!("/api/wps/{file}/confirmation"), json!({ "content": content })).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = w.post(&finance, &format!("/api/wps/{file}/confirmation"), json!({ "content": content })).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("confirmed")));
    w.end().await;
}

#[tokio::test]
async fn the_compliance_report_shows_the_late_and_the_bounced_month() {
    let w = World::demo().await;
    let auditor = w.person(DANIEL).await;
    let (status, months) = w.get(&auditor, "/api/reports/wps-compliance").await;
    assert_eq!(status, StatusCode::OK, "{months}");
    let months = months.as_array().unwrap();
    assert_eq!(months.len(), 14);
    let month = |p: &str| months.iter().find(|m| m["period"] == p).unwrap_or_else(|| panic!("no {p}"));
    let august = month("2026-08");
    assert_eq!(august["compliant"], false, "{august}");
    assert!(money(&august["late"]) > Decimal::ZERO);
    assert_eq!(august["due_date"], "2026-09-01", "Ministerial Resolution 340 of 2026: due on the first, no grace");
    let march = month("2026-03");
    assert_eq!(march["due_date"], "2026-04-16", "before June 2026: due on the first, fifteen days of grace");
    // In March one salary bounced; it was paid again a few days later, inside the grace period, so the month counts as
    // paid in full and on time, and the run shows the repayment file next to the salary files.
    assert_eq!(money(&march["unpaid"]), Decimal::ZERO, "{march}");
    assert_eq!(march["compliant"], true, "{march}");
    let finance = w.person(OMAR).await;
    let (status, detail) = w.get(&finance, &format!("/api/runs/{}", march["run_id"].as_str().unwrap())).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let files = detail["files"].as_array().unwrap();
    let repaid: Vec<_> = files.iter().filter(|f| f["purpose"] == "repayment").collect();
    assert_eq!(repaid.len(), 1, "{detail}");
    assert_eq!(repaid[0]["paid_count"], 1, "{detail}");
    assert!(files.iter().any(|f| f["purpose"] == "salary" && f["rejected_count"] == 1), "{detail}");
    assert_eq!(detail["unpaid"], 0, "{detail}");
    let october = month("2026-10");
    assert_eq!(october["compliant"], true, "{october}");
    assert_eq!(money(&october["share_on_time"]), Decimal::ONE);
    let _ = Uuid::nil();
    w.end().await;
}
