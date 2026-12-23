//! A job queue in PostgreSQL. Workers take the next job with `FOR UPDATE SKIP LOCKED`, so any number of workers in
//! any number of processes never take the same job twice and never wait for each other. A job that fails is tried
//! again later (up to `max_attempts`); a worker that dies leaves its job to be taken again after five minutes. Only
//! the worker that holds a job now can save its outcome: one that was thought dead and comes back changes nothing.

use crate::{
    app::AppState,
    audit, auth,
    documents::{self, Request},
    error::{AppError, Result},
    imports,
};
use chrono::NaiveDate;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgExecutor, PgPool, postgres::PgListener};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use utoipa::ToSchema;
use uuid::Uuid;

const CHANNEL: &str = "ratib_jobs";

pub async fn enqueue(db: impl PgExecutor<'_>, kind: &str, payload: Value, created_by: Option<Uuid>) -> Result<Uuid> {
    let id = Uuid::now_v7();
    sqlx::query!(
        "WITH job AS (INSERT INTO jobs (id, kind, payload, created_by) VALUES ($1, $2, $3, $4) RETURNING id),
              told AS (SELECT pg_notify($5, id::text) FROM job)
         SELECT count(*) FROM told",
        id,
        kind,
        payload,
        created_by,
        CHANNEL
    )
    .fetch_one(db)
    .await?;
    Ok(id)
}

#[derive(Clone, Debug)]
pub struct Taken {
    pub id: Uuid,
    pub kind: String,
    pub payload: Value,
    pub attempts: i32,
    pub max_attempts: i32,
    pub created_by: Option<Uuid>,
}

/// The next job that is due, or None. Jobs that other workers hold are skipped, not waited for.
pub async fn take(db: &PgPool, worker: &str) -> Result<Option<Taken>> {
    let job = sqlx::query!(
        "UPDATE jobs SET status = 'running', locked_at = now(), locked_by = $1, attempts = attempts + 1
          WHERE id = (SELECT id FROM jobs WHERE status = 'queued' AND run_after <= now()
                       ORDER BY run_after, id FOR UPDATE SKIP LOCKED LIMIT 1)
         RETURNING id, kind, payload, attempts, max_attempts, created_by",
        worker
    )
    .fetch_optional(db)
    .await?;
    Ok(job.map(|j| Taken {
        id: j.id,
        kind: j.kind,
        payload: j.payload,
        attempts: j.attempts,
        max_attempts: j.max_attempts,
        created_by: j.created_by,
    }))
}

/// False when another worker has the job by now: `attempts` counts every time that it was taken.
pub async fn finish(db: &PgPool, job: &Taken, result: Value) -> Result<bool> {
    let saved = sqlx::query!(
        "UPDATE jobs SET status = 'done', result = $3, error = NULL, finished_at = now(), locked_at = NULL
          WHERE id = $1 AND status = 'running' AND attempts = $2",
        job.id,
        job.attempts,
        result
    )
    .execute(db)
    .await?;
    Ok(saved.rows_affected() == 1)
}

/// A failure is retried with a growing pause, until the attempts are used up. False as for [`finish`].
pub async fn fail(db: &PgPool, job: &Taken, error: &str, permanent: bool) -> Result<bool> {
    let last = permanent || job.attempts >= job.max_attempts;
    let pause = 2f64.powi(job.attempts.clamp(0, 10));
    let mut tx = db.begin().await?;
    let saved = sqlx::query!(
        "UPDATE jobs SET status = CASE WHEN $3 THEN 'failed' ELSE 'queued' END, error = $4, locked_at = NULL,
                run_after = now() + make_interval(secs => $5), finished_at = CASE WHEN $3 THEN now() END
          WHERE id = $1 AND status = 'running' AND attempts = $2",
        job.id,
        job.attempts,
        last,
        error,
        pause
    )
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if saved && last {
        gave_up(&mut tx, &job.kind, &job.payload).await?;
    }
    tx.commit().await?;
    Ok(saved)
}

/// What a job was for has to know that it will not come any more.
async fn gave_up(db: &mut PgConnection, kind: &str, payload: &Value) -> Result<()> {
    if kind == "import"
        && let Some(id) = import_id(payload)
    {
        imports::gave_up(db, id).await?;
    }
    Ok(())
}

fn import_id(payload: &Value) -> Option<Uuid> {
    payload.get("import_id")?.as_str()?.parse().ok()
}

/// Jobs of a worker that stopped in the middle go back to the queue, unless their attempts are used up: a job that
/// makes its worker crash must not crash every worker for ever.
pub async fn recover(db: &PgPool) -> Result<u64> {
    let mut tx = db.begin().await?;
    let jobs = sqlx::query!(
        "UPDATE jobs SET status = CASE WHEN attempts >= max_attempts THEN 'failed' ELSE 'queued' END,
                error = CASE WHEN attempts >= max_attempts THEN 'The worker stopped during every attempt.' ELSE error END,
                finished_at = CASE WHEN attempts >= max_attempts THEN now() END, locked_at = NULL
          WHERE status = 'running' AND locked_at < now() - interval '5 minutes'
         RETURNING kind, payload, status"
    )
    .fetch_all(&mut *tx)
    .await?;
    for job in jobs.iter().filter(|j| j.status == "failed") {
        gave_up(&mut tx, &job.kind, &job.payload).await?;
    }
    tx.commit().await?;
    Ok(jobs.len() as u64)
}

/// The result of a job, or why it failed and whether trying again is of no use.
type Outcome = std::result::Result<Value, (String, bool)>;

/// A problem is told as it is, and a retry cannot fix it. What went wrong inside is for the log, not for the person
/// who looks at the job.
fn failure(e: AppError) -> (String, bool) {
    let detail = e.problem().detail.unwrap_or_default();
    match e {
        AppError::Problem(_) => (detail, true),
        AppError::Internal(e) => {
            tracing::error!(error = ?e, "a job could not be done");
            (detail, false)
        }
    }
}

/// Runs a job on a task of its own, so that a panic fails the job and not its worker.
async fn guarded(work: impl Future<Output = Outcome> + Send + 'static) -> Outcome {
    tokio::spawn(work).await.unwrap_or_else(|e| {
        tracing::error!(error = %e, "a job panicked");
        Err(("The job stopped in the middle.".into(), false))
    })
}

/// Does one job.
pub async fn handle(state: &AppState, job: &Taken) -> Outcome {
    let today = state.config.today();
    match job.kind.as_str() {
        "document" => {
            let request: Request = serde_json::from_value(job.payload.clone()).map_err(|e| (e.to_string(), true))?;
            document(state, job, &request, today).await.map_err(failure)
        }
        "import" => {
            let id = import_id(&job.payload).ok_or(("no import_id".to_owned(), true))?;
            imports::apply(&state.db, id, today).await.map(|outcome| json!(outcome)).map_err(failure)
        }
        // For the tests of the queue itself.
        "noop" => Ok(job.payload.clone()),
        other => Err((format!("unknown job kind {other}"), true)),
    }
}

/// The document and its line in the audit log: both or neither.
async fn document(state: &AppState, job: &Taken, request: &Request, today: NaiveDate) -> Result<Value> {
    let mut tx = state.db.begin().await?;
    let made = documents::make(&mut tx, request, job.created_by, today).await?;
    audit::system(
        &mut *tx,
        "document.create",
        "document",
        &made.id.to_string(),
        Some(request.employee_id),
        json!({ "kind": request.kind, "lang": request.lang, "job": job.id, "requested_by": job.created_by }),
    )
    .await?;
    tx.commit().await?;
    Ok(json!({ "document_id": made.id, "file_name": made.file_name }))
}

/// One worker: waits for a notification (or five seconds), then takes jobs until none is left.
pub async fn work(state: AppState, name: String, stop: CancellationToken) {
    let mut listener = match PgListener::connect_with(&state.db).await {
        Ok(mut l) => match l.listen(CHANNEL).await {
            Ok(()) => Some(l),
            Err(_) => None,
        },
        Err(_) => None,
    };
    let mut sweep = tokio::time::interval(Duration::from_secs(60));
    let mut tidy = tokio::time::interval(Duration::from_secs(3_600));
    loop {
        loop {
            // No job runs while the demo is written again.
            let Some(_pass) = state.gate.pass().await else { break };
            match take(&state.db, &name).await {
                Ok(Some(job)) => {
                    let work = {
                        let (state, job) = (state.clone(), job.clone());
                        async move { handle(&state, &job).await }
                    };
                    let saved = match guarded(work).await {
                        Ok(result) => finish(&state.db, &job, result).await,
                        Err((error, permanent)) => {
                            tracing::warn!(job = %job.id, kind = %job.kind, error = %error, "job failed");
                            fail(&state.db, &job, &error, permanent).await
                        }
                    };
                    match saved {
                        Ok(true) => {}
                        Ok(false) => tracing::warn!(job = %job.id, "another worker took this job over, its outcome counts"),
                        Err(e) => tracing::error!(error = ?e, "cannot save the outcome of a job"),
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    tracing::warn!(error = ?e, "cannot take a job");
                    break;
                }
            }
            if stop.is_cancelled() {
                return;
            }
        }
        let wait = async {
            match listener.as_mut() {
                Some(l) => {
                    let _ = tokio::time::timeout(Duration::from_secs(5), l.recv()).await;
                }
                None => tokio::time::sleep(Duration::from_millis(500)).await,
            }
        };
        tokio::select! {
            () = stop.cancelled() => return,
            _ = sweep.tick() => {
                if state.gate.is_closed() {
                    continue;
                }
                if let Err(e) = recover(&state.db).await {
                    tracing::warn!(error = ?e, "cannot recover jobs");
                }
            }
            _ = tidy.tick() => {
                if state.gate.is_closed() {
                    continue;
                }
                if let Err(e) = auth::remove_expired(&state.db).await {
                    tracing::warn!(error = ?e, "cannot remove expired sessions");
                }
            }
            () = wait => {}
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct JobView {
    pub id: Uuid,
    pub kind: String,
    /// queued, running, done or failed.
    pub status: String,
    pub attempts: i32,
    pub result: Option<Value>,
    pub error: Option<String>,
}

pub async fn get(db: &PgPool, id: Uuid) -> Result<(JobView, Option<Uuid>)> {
    let j = sqlx::query!("SELECT id, kind, status, attempts, result, error, created_by FROM jobs WHERE id = $1", id)
        .fetch_optional(db)
        .await?
        .ok_or_else(AppError::not_found)?;
    Ok((JobView { id: j.id, kind: j.kind, status: j.status, attempts: j.attempts, result: j.result, error: j.error }, j.created_by))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_job_that_panics_fails_and_its_worker_goes_on() {
        let outcome = guarded(async { panic!("a bug in a template") }).await;
        assert_eq!(outcome, Err(("The job stopped in the middle.".to_owned(), false)));
        assert_eq!(guarded(async { Ok(json!(1)) }).await, Ok(json!(1)));
    }
}
