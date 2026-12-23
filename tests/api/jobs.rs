use crate::support::*;
use ratib_api::{auth, config::Config, imports, jobs};
use reqwest::StatusCode;
use serde_json::json;
use std::{collections::HashSet, time::Duration};
use uuid::Uuid;

fn today(w: &World) -> chrono::NaiveDate {
    w.servers[0].state.config.today()
}

async fn wait_until_done(w: &World, ids: &[Uuid]) {
    for _ in 0..200 {
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs WHERE id = ANY($1) AND status IN ('queued', 'running')")
            .bind(ids)
            .fetch_one(&w.db)
            .await
            .unwrap();
        if left == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the jobs did not finish");
}

#[tokio::test]
async fn many_workers_take_each_job_exactly_once() {
    let config = Config { workers: 3, ..Config::for_tests() };
    let mut w = World::with(config, 2).await;
    w.add_server().await;
    let mut ids = Vec::new();
    for n in 0..60 {
        ids.push(jobs::enqueue(&w.db, "noop", json!({ "n": n }), None).await.unwrap());
    }
    wait_until_done(&w, &ids).await;
    let rows: Vec<(String, i32, Option<String>)> =
        sqlx::query_as("SELECT status, attempts, locked_by FROM jobs WHERE id = ANY($1)").bind(&ids).fetch_all(&w.db).await.unwrap();
    assert_eq!(rows.len(), 60);
    assert!(rows.iter().all(|(status, attempts, _)| status == "done" && *attempts == 1), "{rows:?}");
    let workers: HashSet<String> = rows.iter().filter_map(|(_, _, by)| by.clone()).collect();
    assert!(workers.len() >= 2, "the work is shared: {workers:?}");
    w.end().await;
}

#[tokio::test]
async fn a_job_that_cannot_work_fails_and_says_why() {
    let w = World::demo().await;
    let id = jobs::enqueue(&w.db, "no-such-kind", json!({}), None).await.unwrap();
    wait_until_done(&w, &[id]).await;
    let (status, error): (String, Option<String>) =
        sqlx::query_as("SELECT status, error FROM jobs WHERE id = $1").bind(id).fetch_one(&w.db).await.unwrap();
    assert_eq!(status, "failed");
    assert!(error.unwrap_or_default().contains("unknown job kind"));
    // A job that waits is seen by its owner, not by others.
    let hr = w.person(AISHA).await;
    let priya = w.person(PRIYA).await;
    let theirs = jobs::enqueue(&w.db, "noop", json!({}), Some(hr.id)).await.unwrap();
    let (status, _) = w.get(&priya, &format!("/api/jobs/{theirs}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    w.end().await;
}

/// An import whose worker dies every time (or a database that stays away) must not stay "queued" for ever: the same
/// file could never be sent again.
#[tokio::test]
async fn an_import_that_gives_up_says_so_and_can_be_sent_again() {
    let w = World::with(Config { workers: 0, ..Config::for_tests() }, 1).await;
    let hr = w.person(ROHAN).await;
    let file = json!({ "kind": "time", "file_name": "hours.csv", "content": "employee_no,date,kind,hours,note\nQEF1009,2026-12-21,overtime,2,\n" });
    let (status, queued) = w.post(&hr, "/api/imports", file.clone()).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{queued}");
    for _ in 0..3 {
        assert!(jobs::take(&w.db, "a worker that dies").await.unwrap().is_some());
        sqlx::query("UPDATE jobs SET locked_at = now() - interval '6 minutes' WHERE status = 'running'").execute(&w.db).await.unwrap();
        assert_eq!(jobs::recover(&w.db).await.unwrap(), 1);
    }
    let (_, job) = w.get(&hr, &format!("/api/jobs/{}", queued["job_id"].as_str().unwrap())).await;
    assert_eq!(job["status"], "failed", "{job}");
    let (_, list) = w.get(&hr, "/api/imports").await;
    assert_eq!(list[0]["status"], "failed", "{list}");
    assert!(!list[0]["problems"][0]["message"]["ar"].as_str().unwrap_or_default().is_empty(), "with a reason in both languages: {list}");
    let (status, body) = w.post(&hr, "/api/imports", file).await;
    assert_eq!(status, StatusCode::ACCEPTED, "the same file can be sent again: {body}");
    w.end().await;
}

#[tokio::test]
async fn an_import_is_applied_only_while_its_sender_is_still_hr() {
    let w = World::with(Config { workers: 0, ..Config::for_tests() }, 1).await;
    for (email, change) in [
        ("was.hr@qandeel.demo", "UPDATE users SET roles = ARRAY['employee'] WHERE id = $1"),
        ("gone.hr@qandeel.demo", "UPDATE users SET disabled_at = now() WHERE id = $1"),
    ] {
        let sender = w.user(email, &["hr"], None).await;
        let content = format!("employee_no,date,kind,hours,note\nQEF1009,2026-12-21,overtime,2,{email}\n");
        let (status, queued) =
            w.post(&sender, "/api/imports", json!({ "kind": "time", "file_name": "hours.csv", "content": content })).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{queued}");
        sqlx::query(change).bind(sender.id).execute(&w.db).await.unwrap();
        let id: Uuid = queued["import_id"].as_str().unwrap().parse().unwrap();
        let outcome = imports::apply(&w.db, id, today(&w)).await.unwrap();
        assert_eq!(outcome.status, "rejected", "{email}");
        let posted: i64 =
            sqlx::query_scalar("SELECT count(*) FROM time_entries WHERE import_id = $1").bind(id).fetch_one(&w.db).await.unwrap();
        assert_eq!(posted, 0, "{email}");
    }
    w.end().await;
}

#[tokio::test]
async fn a_file_in_another_encoding_or_with_line_breaks_in_a_label_is_refused() {
    let w = World::with(Config { workers: 0, ..Config::for_tests() }, 1).await;
    let hr = w.person(ROHAN).await;
    let head = "employee_no,period,category,label,amount,label_ar\n";
    for (what, row, column) in [
        ("Windows-1256 read as UTF-8", "QEF1009,2026-12,bonus,Eid bonus,100.00,\u{fffd}\u{fffd}\u{fffd}\n", "file"),
        ("a line break in a label", "QEF1009,2026-12,bonus,\"Eid\nbonus\",100.00,\n", "label"),
        ("a whole row too much", "QEF1009,2026-12,bonus,Eid bonus,1,250.00,,\n", "row"),
    ] {
        let content = format!("{head}{row}");
        let (status, queued) = w.post(&hr, "/api/imports", json!({ "kind": "items", "file_name": "items.csv", "content": content })).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{queued}");
        let outcome = imports::apply(&w.db, queued["import_id"].as_str().unwrap().parse().unwrap(), today(&w)).await.unwrap();
        assert_eq!(outcome.status, "rejected", "{what}");
        let (_, list) = w.get(&hr, "/api/imports").await;
        assert_eq!(list[0]["problems"][0]["column"], column, "{what}: {list}");
        // The file belongs to HR; the list is also the auditor's. Person and amount together stay out of it.
        assert!(!list[0]["problems"].to_string().contains("QEF1009"), "{what}: {}", list[0]);
    }
    // A cell of 100,000 characters is cut in the answer.
    let content = format!("employee_no,date,kind,hours,note\nQEF1009,{},overtime,2,\n", "9".repeat(100_000));
    let (_, queued) = w.post(&hr, "/api/imports", json!({ "kind": "time", "file_name": "junk.csv", "content": content })).await;
    imports::apply(&w.db, queued["import_id"].as_str().unwrap().parse().unwrap(), today(&w)).await.unwrap();
    let (_, list) = w.get(&hr, "/api/imports").await;
    assert!(list[0]["problems"][0]["value"].as_str().unwrap().chars().count() <= 120);
    w.end().await;
}

/// A worker that was thought dead and comes back: the one that has the job now decides about it.
#[tokio::test]
async fn a_worker_that_comes_back_late_changes_nothing() {
    let w = World::with(Config { workers: 0, ..Config::for_tests() }, 1).await;
    let id = jobs::enqueue(&w.db, "noop", json!({}), None).await.unwrap();
    let slow = jobs::take(&w.db, "slow").await.unwrap().expect("the job");
    sqlx::query("UPDATE jobs SET locked_at = now() - interval '6 minutes' WHERE id = $1").bind(id).execute(&w.db).await.unwrap();
    assert_eq!(jobs::recover(&w.db).await.unwrap(), 1);
    let quick = jobs::take(&w.db, "quick").await.unwrap().expect("the job again");
    assert_eq!((quick.id, quick.attempts), (id, 2));
    assert!(!jobs::fail(&w.db, &slow, "too late", true).await.unwrap());
    assert!(!jobs::finish(&w.db, &slow, json!("too late")).await.unwrap());
    let running: String = sqlx::query_scalar("SELECT status FROM jobs WHERE id = $1").bind(id).fetch_one(&w.db).await.unwrap();
    assert_eq!(running, "running");
    assert!(jobs::finish(&w.db, &quick, json!("done")).await.unwrap());
    let result: serde_json::Value = sqlx::query_scalar("SELECT result FROM jobs WHERE id = $1").bind(id).fetch_one(&w.db).await.unwrap();
    assert_eq!(result, "done");
    w.end().await;
}

#[tokio::test]
async fn sessions_that_ran_out_and_old_counters_are_removed() {
    let w = World::with(Config { workers: 0, ..Config::for_tests() }, 1).await;
    let hr = w.person(ROHAN).await;
    sqlx::query("UPDATE refresh_tokens SET expires_at = now() - interval '2 days' WHERE user_id = $1")
        .bind(hr.id)
        .execute(&w.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO rate_limits (key, window_start, hits) VALUES ('old', now() - interval '2 days', 3), ('new', now(), 3)")
        .execute(&w.db)
        .await
        .unwrap();
    let priya = w.person(PRIYA).await;
    auth::remove_expired(&w.db).await.unwrap();
    let left = |user: Uuid| {
        let db = w.db.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM refresh_tokens WHERE user_id = $1").bind(user).fetch_one(&db).await.unwrap()
        }
    };
    assert_eq!((left(hr.id).await, left(priya.id).await), (0, 1));
    let counters: Vec<String> = sqlx::query_scalar("SELECT key FROM rate_limits").fetch_all(&w.db).await.unwrap();
    assert_eq!(counters, ["new"]);
    w.end().await;
}
