use crate::support::*;
use reqwest::{StatusCode, header};
use rust_decimal::Decimal;
use serde_json::{Value, json};

#[tokio::test]
async fn the_journal_balances_and_the_register_adds_up_to_the_run() {
    let w = World::demo().await;
    let finance = w.person(LAYLA).await;
    let (status, journal) = w.get(&finance, "/api/reports/journal?period=2026-11").await;
    assert_eq!(status, StatusCode::OK, "{journal}");
    assert_eq!(money(&journal["debits"]), money(&journal["credits"]));
    let debits: Decimal = journal["lines"].as_array().unwrap().iter().map(|l| money(&l["debit"])).sum();
    assert_eq!(debits, money(&journal["debits"]));
    let lines = journal["lines"].as_array().unwrap();
    let payable = lines.iter().find(|l| l["account"] == "2100").expect("salaries payable");
    // The words of the journal come in both languages; the file for the accounting program stays in English.
    assert_eq!(payable["account_name"], json!({ "en": "Salaries payable", "ar": "رواتب مستحقة الدفع" }));
    assert_eq!(payable["memo"], json!({ "en": "Payroll November 2026", "ar": "رواتب نوفمبر 2026" }));
    for line in lines {
        let arabic = line["account_name"]["ar"].as_str().unwrap();
        assert!(arabic.chars().any(|c| ('\u{0600}'..='\u{06FF}').contains(&c)), "{line}");
        assert_ne!(line["account_name"]["en"], line["account_name"]["ar"], "{line}");
    }
    let csv = w.fetch(&finance, "/api/reports/journal?period=2026-11&format=csv").await.text().await.unwrap();
    assert!(csv.contains(",Salaries payable,") && csv.contains(",Payroll November 2026"), "{csv}");
    assert!(!csv.chars().any(|c| ('\u{0600}'..='\u{06FF}').contains(&c)), "{csv}");

    let (status, register) = w.get(&finance, "/api/reports/register?period=2026-11").await;
    assert_eq!(status, StatusCode::OK);
    let run = w.run_of("2026-11").await;
    let (net, headcount): (Decimal, i32) =
        sqlx::query_as("SELECT net, headcount FROM payroll_runs WHERE id = $1").bind(run).fetch_one(&w.db).await.unwrap();
    assert_eq!(money(&register["totals"]["net"]), net);
    assert_eq!(register["rows"].as_array().unwrap().len() as i32, headcount);
    // No journal for a month that is not approved.
    let (status, _) = w.get(&finance, "/api/reports/journal?period=2026-12").await;
    assert_eq!(status, StatusCode::CONFLICT);
    w.end().await;
}

#[tokio::test]
async fn csv_files_are_safe_to_open_in_a_spreadsheet() {
    let w = World::demo().await;
    let hr = w.person(AISHA).await;
    sqlx::query("UPDATE employees SET name = '=HYPERLINK(\"http://example.com\")' WHERE employee_no = 'QEF1009'")
        .execute(&w.db)
        .await
        .unwrap();
    let response = w.fetch(&hr, "/api/reports/register?period=2026-11&format=csv").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers()[header::CONTENT_TYPE].to_str().unwrap().starts_with("text/csv"));
    let csv = response.text().await.unwrap();
    assert!(csv.starts_with("employee_no,"), "{}", &csv[..80.min(csv.len())]);
    assert!(csv.contains("'=HYPERLINK"), "a formula is written as text");
    assert!(!csv.contains(",=HYPERLINK") && !csv.contains("\"=HYPERLINK"));
    w.end().await;
}

#[tokio::test]
async fn provisions_and_costs_for_the_month() {
    let w = World::demo().await;
    let finance = w.person(OMAR).await;
    let (status, provisions) = w.get(&finance, "/api/reports/provisions?period=2026-11").await;
    assert_eq!(status, StatusCode::OK, "{provisions}");
    let gratuity = money(&provisions["gratuity"]);
    assert!(gratuity > Decimal::from(500_000), "about 115 people, many years: {gratuity}");
    assert!(gratuity > money(&provisions["gratuity_before"]), "the liability grows month by month");
    assert!(money(&provisions["leave"]) > Decimal::ZERO);
    let (status, cost) = w.get(&finance, "/api/reports/cost?from=2026-10&to=2026-11").await;
    assert_eq!(status, StatusCode::OK, "{cost}");
    let rows = cost.as_array().unwrap();
    assert!(rows.iter().any(|r| r["cost_centre"] == "CC-120"));
    let (status, by_branch) = w.get(&finance, "/api/reports/cost?from=2026-11&to=2026-11&by=branch").await;
    assert_eq!(status, StatusCode::OK, "{by_branch}");
    w.end().await;
}

#[tokio::test]
async fn what_if_i_leave_on_a_given_day() {
    let w = World::demo().await;
    let priya = w.person(PRIYA).await;
    let (status, estimate) = w.post(&priya, "/api/eos/estimate", json!({ "last_day": "2027-06-30" })).await;
    assert_eq!(status, StatusCode::OK, "{estimate}");
    assert_eq!(estimate["name"]["en"], "Priya Nair");
    let gratuity = money(&estimate["gratuity"]["amount"]);
    assert!(gratuity > Decimal::from(50_000), "eight years on 12,000 basic: {gratuity}");
    assert!(!estimate["lines"].as_array().unwrap().is_empty());
    // Not for somebody else.
    let suresh = w.employee("Suresh Pillai").await;
    let (status, _) = w.post(&priya, "/api/eos/estimate", json!({ "employee_id": suresh, "last_day": "2026-12-18" })).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = w.post(&priya, "/api/eos/estimate", json!({ "last_day": "2010-01-01" })).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    w.end().await;
}

#[tokio::test]
async fn the_dashboard_and_the_rules_with_their_sources() {
    let w = World::demo().await;
    let hr = w.person(AISHA).await;
    let (status, dashboard) = w.get(&hr, "/api/dashboard").await;
    assert_eq!(status, StatusCode::OK, "{dashboard}");
    assert_eq!(dashboard["current"]["period"], "2026-12");
    assert_eq!(dashboard["current"]["status"], "draft");
    assert!(dashboard["headcount"].as_i64().unwrap() >= 110);
    assert!(dashboard["nationals"].as_i64().unwrap() >= 4);
    assert!(dashboard["trend"].as_array().unwrap().len() >= 14);
    let (status, rules) = w.call(None, reqwest::Method::GET, "/api/rules", None).await;
    assert_eq!(status, StatusCode::OK);
    let sets = rules.as_array().unwrap();
    assert_eq!(sets.len(), 2);
    let text = rules.to_string();
    assert!(text.contains("Federal Decree-Law No. 33 of 2021 on Labour Relations, Art. 51"), "the gratuity rule cites the law");
    // Every value also reads in words, in both languages: "25%", "15 days", "15 يومًا", "Basic ÷ 30".
    let in_force = sets.iter().find(|s| s["in_force"] == true).unwrap();
    let rule = |path: &str| in_force["rules"].as_array().unwrap().iter().find(|r| r["path"] == path).unwrap().clone();
    assert_eq!(rule("overtime.normal_premium")["value"], "0.25");
    assert_eq!(rule("overtime.normal_premium")["value_text"], json!({ "en": "25%", "ar": "25%" }));
    assert_eq!(rule("sick_leave.full_pay_days")["value_text"], json!({ "en": "15 days", "ar": "15 يومًا" }));
    assert_eq!(rule("gratuity.daily_divisor")["value"], "thirty");
    assert_eq!(rule("gratuity.daily_divisor")["value_text"], json!({ "en": "Basic ÷ 30", "ar": "الأساسي ÷ 30" }));
    assert_eq!(rule("gratuity.nationals_excluded")["value_text"], json!({ "en": "Yes", "ar": "نعم" }));
    for set in sets {
        for r in set["rules"].as_array().unwrap() {
            assert!(!r["value_text"]["en"].as_str().unwrap().is_empty() && !r["value_text"]["ar"].as_str().unwrap().is_empty(), "{r}");
            assert_ne!(r["value_text"]["en"], r["value"], "{r}");
        }
    }
    // The rules in a payslip's explanation carry the words too.
    let mine = w.get(&hr, "/api/me/payslips").await.1;
    let (status, slip) = w.get(&hr, &format!("/api/payslips/{}", mine[0]["id"].as_str().unwrap())).await;
    assert_eq!(status, StatusCode::OK, "{slip}");
    assert!(slip.to_string().contains(r#""value_text":{"ar":"#) || slip.to_string().contains(r#""value_text":{"en":"#), "{slip}");
    w.end().await;
}

/// The app draws every salary as a bar of its parts: wherever a list gives them, they make up gross pay, and less
/// the deductions the net pay.
#[tokio::test]
async fn the_parts_of_every_payslip_and_every_run_give_the_net() {
    let w = World::demo().await;
    let (hr, priya) = (w.person(AISHA).await, w.person(PRIYA).await);
    let december = w.run_of("2026-12").await;
    w.post(&hr, &format!("/api/runs/{december}/calculate"), json!({})).await;
    let amount = |row: &Value, field: &str| -> Decimal {
        let text = row[field].as_str().unwrap_or_else(|| panic!("{field} in {row}"));
        assert!(text == "0" || text.split_once('.').is_some_and(|(_, fils)| fils.len() == 2), "{field}: {text}");
        text.parse().unwrap()
    };
    let sum = |row: &Value, fields: &[&str]| fields.iter().map(|f| amount(row, f)).sum::<Decimal>();
    let parts = ["basic", "allowances", "overtime", "other"];

    let (_, runs) = w.get(&hr, "/api/runs").await;
    let runs = runs.as_array().unwrap();
    assert_eq!(runs.len(), 15);
    let mut with_overtime = 0;
    for run in runs {
        assert_eq!(sum(run, &parts), amount(run, "gross"), "{run}");
        assert_eq!(sum(run, &parts) - amount(run, "deductions"), amount(run, "net"), "{run}");
        let (_, slips) = w.get(&hr, &format!("/api/runs/{}/payslips", run["id"].as_str().unwrap())).await;
        let slips = slips.as_array().unwrap();
        assert_eq!(slips.len() as i64, run["headcount"].as_i64().unwrap());
        for slip in slips {
            assert_eq!(sum(slip, &parts) - amount(slip, "deductions"), amount(slip, "net"), "{} {slip}", run["period"]);
            with_overtime += i32::from(amount(slip, "overtime") > Decimal::ZERO);
        }
        for part in parts {
            assert_eq!(slips.iter().map(|s| amount(s, part)).sum::<Decimal>(), amount(run, part), "{part} of {}", run["period"]);
        }
        // The register divides in the same way.
        let (_, register) = w.get(&hr, &format!("/api/reports/register?period={}", run["period"].as_str().unwrap())).await;
        for part in parts {
            assert_eq!(amount(&register["totals"], part), amount(run, part), "{part} of {}", run["period"]);
        }
    }
    assert!(with_overtime > 100, "{with_overtime} payslips with overtime");
    // Since June 2026 salaries are due on the first day of the next month; before that there were 15 more days.
    let due = |period: &str| runs.iter().find(|r| r["period"] == period).unwrap()["wps_due"].clone();
    assert_eq!((due("2026-12"), due("2026-03")), (json!("2027-01-01"), json!("2026-04-16")));

    let (_, mine) = w.get(&priya, "/api/me/payslips").await;
    assert_eq!(mine.as_array().unwrap().len(), 14);
    for slip in mine.as_array().unwrap() {
        let earned = sum(slip, &["basic", "housing", "transport", "overtime", "other"]);
        assert_eq!(earned, amount(slip, "gross"), "{slip}");
        assert_eq!(earned - amount(slip, "deductions"), amount(slip, "net"), "{slip}");
    }
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log").fetch_one(&w.db).await.unwrap();
    let (_, people) = w.get(&hr, "/api/employees?status=all").await;
    for person in people.as_array().unwrap() {
        assert_eq!(sum(person, &["basic", "housing", "transport", "other"]), amount(person, "monthly_gross"), "{person}");
        assert!(amount(person, "basic") > Decimal::ZERO, "{person}");
    }
    w.get(&hr, "/api/runs").await;
    w.get(&priya, "/api/me/payslips").await;
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log").fetch_one(&w.db).await.unwrap();
    assert_eq!(after - before, 1, "one entry for the list of people, none for totals and none for the own payslips");
    w.end().await;
}
