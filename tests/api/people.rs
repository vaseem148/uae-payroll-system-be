use crate::support::*;
use reqwest::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

async fn new_employee(w: &World) -> Value {
    let branch: Uuid = sqlx::query_scalar("SELECT id FROM branches WHERE code = 'DXB'").fetch_one(&w.db).await.unwrap();
    let department: Uuid = sqlx::query_scalar("SELECT id FROM departments WHERE code = 'FM'").fetch_one(&w.db).await.unwrap();
    json!({
        "name": "Lalitha Venkat",
        "name_ar": "لاليثا فينكات",
        "email": "lalitha.venkat@qandeel.demo",
        "phone": "+971 50 555 0199",
        "nationality": "IN",
        "gender": "female",
        "birth_date": "1994-07-21",
        "branch_id": branch,
        "department_id": department,
        "manager_id": null,
        "job_title": "Site Coordinator",
        "job_title_ar": "منسقة موقع",
        "person_id": "10987654321098",
        "labour_card_no": "998877665",
        "emirates_id": ratib_engine::ids::emirates_id(1994, 7_654_321),
        "join_date": "2026-12-20",
        "contract": { "effective_from": "2026-12-20", "basic": "4800", "housing": "1700", "transport": "500", "other": "0", "note": "Contract at joining" },
        "bank": { "bank_name": "Mangrove Bank", "iban": ratib_engine::ids::iban_ae("061", "0000000098765432").unwrap(), "routing_code": "806110103" }
    })
}

#[tokio::test]
async fn a_new_employee_has_valid_identifiers_and_joins_the_open_month() {
    let w = World::demo().await;
    let hr = w.person(AISHA).await;
    let good = new_employee(&w).await;
    for (field, value, code) in [
        // The example IBAN of the UAE banks with one check digit changed.
        ("iban", json!("AE080331234567890123456"), "iban"),
        ("emirates_id", json!("784-1994-7654321-0"), "emirates_id"),
        ("person_id", json!("1234"), "person_id"),
        ("phone", json!("+44 20 7946 0000"), "phone"),
        ("routing_code", json!("12"), "routing_code"),
    ] {
        let mut bad = good.clone();
        match field {
            "iban" | "routing_code" => bad["bank"][field] = value,
            _ => bad[field] = value,
        }
        let (status, body) = w.post(&hr, "/api/employees", bad).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{field}: {body}");
        assert_eq!(body["field"], code);
    }
    let mut national = good.clone();
    national["pension_scheme"] = json!("gpssa_2023");
    let (status, body) = w.post(&hr, "/api/employees", national).await;
    assert_eq!((status, body["field"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("pension_scheme")));

    let (status, created) = w.post(&hr, "/api/employees", good.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["id"].as_str().unwrap();
    let phone: String = sqlx::query_scalar("SELECT phone FROM employees WHERE id = $1::uuid").bind(id).fetch_one(&w.db).await.unwrap();
    assert_eq!(phone, "+971505550199", "typed with spaces, kept without");
    let (status, again) = w.post(&hr, "/api/employees", good).await;
    assert_eq!(status, StatusCode::CONFLICT, "the same email and ids twice: {again}");

    let run = w.run_of("2026-12").await;
    let (_, outcome) = w.post(&hr, &format!("/api/runs/{run}/calculate"), json!({})).await;
    let paid: i64 = sqlx::query_scalar::<_, i32>("SELECT days_employed FROM payslips WHERE run_id = $1 AND employee_id = $2::uuid")
        .bind(run)
        .bind(id)
        .fetch_one(&w.db)
        .await
        .map(i64::from)
        .unwrap();
    assert_eq!(paid, 12, "20 to 31 December: {outcome}");
    w.end().await;
}

#[tokio::test]
async fn reading_somebody_elses_salary_leaves_a_trace() {
    let w = World::demo().await;
    let hr = w.person(AISHA).await;
    let priya = w.person(PRIYA).await;
    let suresh = w.employee("Suresh Pillai").await;
    let count = |subject: Uuid| {
        let db = w.db.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM audit_log WHERE action = 'salary.read' AND subject_employee = $1")
                .bind(subject)
                .fetch_one(&db)
                .await
                .unwrap()
        }
    };
    let before = count(suresh).await;
    let (status, detail) = w.get(&hr, &format!("/api/employees/{suresh}")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!detail["contracts"].as_array().unwrap().is_empty());
    assert_eq!(count(suresh).await, before + 1);
    let row: (String, String) = sqlx::query_as(
        "SELECT actor_name, actor_role FROM audit_log WHERE action = 'salary.read' AND subject_employee = $1 ORDER BY seq DESC LIMIT 1",
    )
    .bind(suresh)
    .fetch_one(&w.db)
    .await
    .unwrap();
    assert_eq!(row, ("Aisha Rahman".to_owned(), "hr+employee".to_owned()));
    // Her own payslips: not a read of somebody else's salary.
    let own = priya.employee_id.unwrap();
    let before = count(own).await;
    let (status, mine) = w.get(&priya, "/api/me/payslips").await;
    assert_eq!(status, StatusCode::OK);
    let first = mine[0]["id"].as_str().unwrap();
    let (status, _) = w.get(&priya, &format!("/api/payslips/{first}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(count(own).await, before);
    // The full IBAN only for HR and the owner.
    let (_, seen_by_finance) = w.get(&w.person(OMAR).await, &format!("/api/employees/{suresh}")).await;
    let masked = seen_by_finance["bank"]["iban"].as_str().unwrap();
    assert!(masked.contains('•') || masked.contains('*'), "{masked}");
    w.end().await;
}

#[tokio::test]
async fn recent_inputs_come_as_parts_for_the_app_to_word() {
    let w = World::demo().await;
    let rohan = w.person(ROHAN).await;
    let paolo = w.employee("Paolo Reyes").await;
    let item = json!({ "category": "allowance", "label": "Site allowance", "label_ar": "بدل موقع", "amount": "300.00",
                       "start_period": "2026-12", "end_period": "2027-03", "recurring": true });
    let (status, body) = w.post(&rohan, &format!("/api/employees/{paolo}/items"), item).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let time = json!({ "date": "2026-12-09", "kind": "overtime", "hours": "1.5", "note": "Chiller check after hours" });
    let (status, body) = w.post(&rohan, &format!("/api/employees/{paolo}/time"), time).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (status, detail) = w.get(&rohan, &format!("/api/employees/{paolo}")).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let inputs = detail["inputs"].as_array().unwrap();
    let find = |kind: &str, date: &str| {
        inputs.iter().find(|i| i["kind"] == kind && i["date"] == date).unwrap_or_else(|| panic!("no {kind} on {date} in {inputs:?}"))
    };
    for i in inputs {
        assert!(i.get("detail").is_none(), "no sentence in English any more: {i}");
    }
    let allowance = inputs.iter().find(|i| i["label"]["en"] == "Site allowance").unwrap();
    assert_eq!(
        (&allowance["category"], &allowance["recurring"], &allowance["until"], &allowance["note"]),
        (&json!("allowance"), &json!(true), &json!("2027-03"), &json!(""))
    );
    assert_eq!(allowance["label"]["ar"], "بدل موقع");
    let overtime = find("time", "2026-12-09");
    assert_eq!(
        (&overtime["note"], &overtime["amount"], &overtime["category"], &overtime["instalment"]),
        (&json!("Chiller check after hours"), &json!("1.50"), &json!(null), &json!(null))
    );
    // The advance of the story: 6,000 at 2,000 a month from December.
    let advance = inputs.iter().find(|i| i["kind"] == "advance" && i["from"] == "2026-12").unwrap();
    assert_eq!(
        (&advance["amount"], &advance["instalment"], &advance["from"], &advance["note"]),
        (&json!("6000.00"), &json!("2000.00"), &json!("2026-12"), &json!("Family emergency"))
    );
    assert_eq!((&advance["recurring"], &advance["until"]), (&json!(false), &json!(null)));
    w.end().await;
}

#[tokio::test]
async fn employees_see_only_themselves() {
    let w = World::demo().await;
    let priya = w.person(PRIYA).await;
    let (status, _) = w.get(&priya, "/api/employees").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let suresh = w.employee("Suresh Pillai").await;
    let (status, _) = w.get(&priya, &format!("/api/employees/{suresh}")).await;
    assert!(matches!(status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND), "{status}");
    for path in ["/api/reports/register?period=2026-11", "/api/audit", "/api/dashboard", "/api/runs"] {
        let (status, _) = w.get(&priya, path).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
    }
    // The auditor reads everything and changes nothing.
    let auditor = w.person(DANIEL).await;
    let (status, list) = w.get(&auditor, "/api/employees").await;
    assert_eq!(status, StatusCode::OK);
    assert!(list.as_array().unwrap().len() >= 110, "everybody who works here now");
    let (status, _) =
        w.post(&auditor, &format!("/api/employees/{suresh}/time"), json!({ "date": "2026-12-01", "kind": "overtime", "hours": "1" })).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    w.end().await;
}

#[tokio::test]
async fn a_new_contract_version_closes_the_one_before() {
    let w = World::demo().await;
    let hr = w.person(AISHA).await;
    let paolo = w.employee("Paolo Reyes").await;
    let run = w.run_of("2026-12").await;
    w.prepare(&hr, run).await;
    let (status, body) = w
        .post(
            &hr,
            &format!("/api/employees/{paolo}/contracts"),
            json!({ "effective_from": "2026-12-16", "basic": "5000", "housing": "1800", "transport": "500", "other": "0", "note": "Promotion" }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (_, detail) = w.get(&hr, &format!("/api/employees/{paolo}")).await;
    let contracts = detail["contracts"].as_array().unwrap();
    let newest = contracts.iter().max_by_key(|c| c["version"].as_i64()).unwrap();
    let before = contracts.iter().find(|c| c["version"].as_i64() == Some(newest["version"].as_i64().unwrap() - 1)).unwrap();
    assert_eq!(before["effective_to"], "2026-12-15");
    let (_, detail) = w.get(&hr, &format!("/api/runs/{run}")).await;
    assert_eq!(detail["run"]["stale"], true);
    // A contract version is never edited afterwards, not even by SQL.
    let refused = sqlx::query("UPDATE contracts SET basic = 1 WHERE employee_id = $1").bind(paolo).execute(&w.db).await;
    assert!(refused.unwrap_err().to_string().contains("never changed"));
    w.end().await;
}
