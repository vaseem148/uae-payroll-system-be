use crate::support::*;
use reqwest::StatusCode;
use serde_json::json;

#[tokio::test]
async fn the_log_names_who_did_it_in_both_languages() {
    let w = World::demo().await;
    let (hr, auditor) = (w.person(AISHA).await, w.person(DANIEL).await);
    let suresh = w.employee("Suresh Pillai").await;
    let (status, _) = w.get(&hr, &format!("/api/employees/{suresh}")).await;
    assert_eq!(status, StatusCode::OK);
    let (status, read) = w.get(&auditor, "/api/audit?action=salary.read&limit=1").await;
    assert_eq!(status, StatusCode::OK, "{read}");
    assert_eq!(read[0]["actor"], json!({ "en": "Aisha Rahman", "ar": "عائشة رحمن" }), "{read}");
    assert_eq!(read[0]["subject"], json!({ "en": "Suresh Pillai", "ar": "سوريش بيلاي" }), "{read}");
    // What Ratib did by itself.
    let (_, seeded) = w.get(&auditor, "/api/audit?action=demo.seed").await;
    assert_eq!(seeded[0]["actor"], json!({ "en": "Ratib", "ar": "راتب" }), "{seeded}");
    assert_eq!(seeded[0]["role"], "system");
    w.end().await;
}

#[tokio::test]
async fn the_audit_log_is_a_chain_that_nobody_can_edit() {
    let w = World::demo().await;
    let auditor = w.person(DANIEL).await;
    let (status, check) = w.get(&auditor, "/api/audit/verify").await;
    assert_eq!(status, StatusCode::OK, "{check}");
    assert!(check["checked"].as_i64().unwrap() > 100, "{check}");
    assert!(check["broken_at"].is_null());
    for sql in ["UPDATE audit_log SET actor_name = 'Nobody' WHERE seq = 3", "DELETE FROM audit_log WHERE seq = 3", "TRUNCATE audit_log"] {
        let error = sqlx::query(sql).execute(&w.db).await.expect_err(sql).to_string();
        assert!(error.contains("append only"), "{sql}: {error}");
    }
    let (status, rows) = w.get(&auditor, "/api/audit?limit=5").await;
    assert_eq!(status, StatusCode::OK);
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 5);
    assert!(rows[0]["seq"].as_i64() > rows[1]["seq"].as_i64(), "newest first");
    w.end().await;
}

#[tokio::test]
async fn a_row_changed_behind_the_triggers_breaks_the_chain_there() {
    let w = World::demo().await;
    // Somebody with the power to switch the trigger off: the chain still tells.
    let mut tx = w.db.begin().await.unwrap();
    sqlx::query("ALTER TABLE audit_log DISABLE TRIGGER audit_log_append_only").execute(&mut *tx).await.unwrap();
    sqlx::query("UPDATE audit_log SET details = '{\"period\": \"2025-01\"}' WHERE seq = 40").execute(&mut *tx).await.unwrap();
    sqlx::query("ALTER TABLE audit_log ENABLE TRIGGER audit_log_append_only").execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    let (_, check) = w.get(&w.person(DANIEL).await, "/api/audit/verify").await;
    assert_eq!(check["broken_at"], 40, "{check}");
    w.end().await;
}

/// Runs SQL with the append-only triggers off, like somebody who owns the database, and gives the chain's answer.
async fn tampered(w: &World, auditor: &Person, statements: &[&'static str]) -> serde_json::Value {
    let mut tx = w.db.begin().await.unwrap();
    sqlx::query("ALTER TABLE audit_log DISABLE TRIGGER USER").execute(&mut *tx).await.unwrap();
    for sql in statements {
        sqlx::query(*sql).execute(&mut *tx).await.unwrap();
    }
    sqlx::query("ALTER TABLE audit_log ENABLE TRIGGER USER").execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    w.get(auditor, "/api/audit/verify").await.1
}

#[tokio::test]
async fn a_row_removed_or_two_rows_swapped_break_the_chain_there() {
    let w = World::demo().await;
    let auditor = w.person(DANIEL).await;
    let check = tampered(&w, &auditor, &["DELETE FROM audit_log WHERE seq = 40"]).await;
    assert_eq!((check["intact"].as_bool(), check["broken_at"].as_i64()), (Some(false), Some(41)), "{check}");
    w.end().await;

    // The contents of two rows change places; numbers and hashes stay where they were.
    let w = World::demo().await;
    let auditor = w.person(DANIEL).await;
    let swap =
        "UPDATE audit_log a SET at = b.at, actor_id = b.actor_id, actor_name = b.actor_name, actor_role = b.actor_role, action = b.action,
                       entity = b.entity, entity_id = b.entity_id, subject_employee = b.subject_employee, details = b.details
                  FROM audit_log b WHERE (a.seq, b.seq) IN ((50, 51), (51, 50))";
    let check = tampered(&w, &auditor, &[swap]).await;
    assert_eq!(check["broken_at"], 50, "{check}");
    w.end().await;

    // Whole rows change places: the numbers are swapped, hashes and all.
    let w = World::demo().await;
    let auditor = w.person(DANIEL).await;
    let renumber = [
        "UPDATE audit_log SET seq = -50 WHERE seq = 50",
        "UPDATE audit_log SET seq = 50 WHERE seq = 51",
        "UPDATE audit_log SET seq = 51 WHERE seq = -50",
    ];
    let check = tampered(&w, &auditor, &renumber).await;
    assert_eq!(check["broken_at"], 50, "{check}");
    w.end().await;
}

#[tokio::test]
async fn the_newest_rows_cannot_be_removed_unseen() {
    let w = World::demo().await;
    let (hr, auditor) = (w.person(AISHA).await, w.person(DANIEL).await);
    let suresh = w.employee("Suresh Pillai").await;
    w.get(&hr, &format!("/api/employees/{suresh}")).await;
    let last: i64 = sqlx::query_scalar("SELECT max(seq) FROM audit_log").fetch_one(&w.db).await.unwrap();
    // The trace of the last read is removed. What is left is a whole chain, one row shorter.
    let check = tampered(&w, &auditor, &["DELETE FROM audit_log WHERE seq = (SELECT max(seq) FROM audit_log)"]).await;
    assert_eq!((check["intact"].as_bool(), check["broken_at"].as_i64()), (Some(false), Some(last)), "{check}");
    // It stays broken: rows written afterwards do not cover the hole, the first of them is where it shows.
    w.get(&hr, &format!("/api/employees/{suresh}")).await;
    let (_, check) = w.get(&auditor, "/api/audit/verify").await;
    assert_eq!((check["intact"].as_bool(), check["broken_at"].as_i64()), (Some(false), Some(last + 1)), "{check}");
    w.end().await;
}

#[tokio::test]
async fn every_step_of_a_run_is_in_the_log() {
    let w = World::demo().await;
    let (hr, finance) = (w.person(AISHA).await, w.person(OMAR).await);
    let run = w.run_of("2026-12").await;
    w.approve(&hr, &finance, run).await;
    w.pay_and_lock(&finance, run).await;
    let actions: Vec<(String, String)> = sqlx::query_as("SELECT action, actor_name FROM audit_log WHERE entity_id = $1 ORDER BY seq")
        .bind(run.to_string())
        .fetch_all(&w.db)
        .await
        .unwrap();
    let names: Vec<&str> = actions.iter().map(|(a, _)| a.as_str()).collect();
    for step in ["run.create", "run.calculate", "issue.acknowledge", "run.submit", "run.approve", "wps.generate", "run.paid", "run.lock"] {
        assert!(names.contains(&step), "{step} is missing from {names:?}");
    }
    assert!(actions.iter().any(|(a, who)| a == "run.approve" && who == "Omar Haddad"));
    w.end().await;
}
