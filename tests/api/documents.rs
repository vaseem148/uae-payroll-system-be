use crate::support::*;
use reqwest::{StatusCode, header};
use serde_json::{Value, json};

/// Asks for a document and waits for the job queue to make it.
async fn make(w: &World, who: &Person, request: Value) -> Value {
    let (status, started) = w.post(who, "/api/documents", request).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    let job = started["job_id"].as_str().unwrap();
    for _ in 0..6 {
        let (status, view) = w.get(who, &format!("/api/jobs/{job}?wait=10")).await;
        assert_eq!(status, StatusCode::OK, "{view}");
        match view["status"].as_str() {
            Some("done") => return view,
            Some("failed") => panic!("the job failed: {view}"),
            _ => {}
        }
    }
    panic!("the document took too long");
}

async fn pdf(w: &World, who: &Person, document: &str) -> Vec<u8> {
    let response = w.fetch(who, &format!("/api/documents/{document}")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/pdf");
    let bytes = response.bytes().await.unwrap().to_vec();
    assert!(bytes.starts_with(b"%PDF-"), "a PDF");
    bytes
}

#[tokio::test]
async fn an_employee_gets_her_payslip_as_a_pdf_in_english_and_arabic() {
    let w = World::demo().await;
    let priya = w.person(PRIYA).await;
    let (_, mine) = w.get(&priya, "/api/me/payslips").await;
    let november = mine.as_array().unwrap().iter().find(|p| p["period"] == "2026-11").unwrap()["id"].as_str().unwrap().to_owned();
    let mut sizes = Vec::new();
    for lang in ["en", "ar"] {
        let done = make(&w, &priya, json!({ "kind": "payslip", "payslip_id": november, "lang": lang })).await;
        let document = done["result"]["document_id"].as_str().unwrap();
        let bytes = pdf(&w, &priya, document).await;
        assert!(bytes.len() > 10_000, "fonts are embedded: {} bytes", bytes.len());
        sizes.push(bytes.len());
    }
    assert_ne!(sizes[0], sizes[1], "two different documents");
    let (_, documents) = w.get(&priya, "/api/me/documents").await;
    assert_eq!(documents.as_array().unwrap().len(), 2);
    // Somebody else cannot fetch them.
    let other = w.user("someone.else@qandeel.demo", &["employee"], Some("QEF1009")).await;
    let id = documents[0]["id"].as_str().unwrap();
    let response = w.fetch(&other, &format!("/api/documents/{id}")).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let (status, _) = w.post(&other, "/api/documents", json!({ "kind": "payslip", "payslip_id": november, "lang": "en" })).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    w.end().await;
}

#[tokio::test]
async fn letters_for_the_bank_and_for_a_landlord() {
    let w = World::demo().await;
    let priya = w.person(PRIYA).await;
    for kind in ["salary_certificate", "salary_transfer_letter"] {
        let done = make(&w, &priya, json!({ "kind": kind, "lang": "en" })).await;
        pdf(&w, &priya, done["result"]["document_id"].as_str().unwrap()).await;
    }
    // HR makes one for somebody, in Arabic.
    let hr = w.person(AISHA).await;
    let bilal = w.employee("Bilal Qureshi").await;
    let done = make(&w, &hr, json!({ "kind": "salary_certificate", "employee_id": bilal, "lang": "ar" })).await;
    pdf(&w, &hr, done["result"]["document_id"].as_str().unwrap()).await;
    let made: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE action = 'document.create'").fetch_one(&w.db).await.unwrap();
    assert_eq!(made, 3);
    // Suresh left on 18 December: a letter that says he works here and earns a salary would not be true.
    let suresh = w.employee("Suresh Pillai").await;
    let (status, body) = w.post(&hr, "/api/documents", json!({ "kind": "salary_certificate", "employee_id": suresh, "lang": "en" })).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("not_employed")));
    w.end().await;
}

#[tokio::test]
async fn identifiers_in_an_arabic_letter_read_left_to_right() {
    use ratib_api::documents::{Kind, Lang, letter_data};
    let w = World::demo().await;
    let priya = w.person(PRIYA).await;
    let employee = priya.employee_id.unwrap();
    let (id, iban): (String, String) =
        sqlx::query_as("SELECT e.emirates_id, b.iban FROM employees e JOIN bank_accounts b ON b.employee_id = e.id WHERE e.id = $1")
            .bind(employee)
            .fetch_one(&w.db)
            .await
            .unwrap();
    let mut conn = w.db.acquire().await.unwrap();
    let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 22).unwrap();
    // Without the isolate, an Arabic paragraph shows "784-1993-1230868-9" as "9-1230868-1993-784".
    let certificate = letter_data(&mut conn, Kind::SalaryCertificate, employee, Lang::Ar, today, "RTB-TEST").await.unwrap().to_string();
    assert!(certificate.contains(&format!("\u{2066}{id}\u{2069}")), "{certificate}");
    // Priya is a woman: the Arabic verbs agree ("تعمل … وتشغل", not "يعمل … ويشغل").
    assert!(certificate.contains("تعمل لدى") && certificate.contains("وتشغل") && !certificate.contains("يعمل"), "{certificate}");
    assert!(certificate.contains("طلب الموظفة "), "{certificate}");
    let transfer = letter_data(&mut conn, Kind::SalaryTransferLetter, employee, Lang::Ar, today, "RTB-TEST").await.unwrap().to_string();
    assert!(transfer.contains(&format!("\u{2066}{iban}\u{2069}")), "{transfer}");
    assert!(transfer.contains("طلب الموظفة."), "{transfer}");
    // English needs no isolate.
    let english = letter_data(&mut conn, Kind::SalaryCertificate, employee, Lang::En, today, "RTB-TEST").await.unwrap().to_string();
    assert!(english.contains(&id) && !english.contains('\u{2066}'), "{english}");
    drop(conn);
    w.end().await;
}
