//! Keeps the demo's story current. The story is written for a day (see `plan`), and written again when it no longer
//! reaches yesterday: at start, so that a host that slept catches up, and after 03:00 every night (UAE time); at once
//! when the month turned; and when a seed stopped half-way. While it is written, every endpoint but `/api/health`
//! answers 503 `demo_rebuilding`, and the job workers wait.
//!
//! Only a database that the demo wrote is ever emptied: one that holds data without the demo's row in `demo_state` is
//! left alone, and the server says so in its log.

use crate::{app::AppState, clock};
use chrono::{NaiveDate, Timelike, Utc};
use ratib_engine::Period;
use sqlx::PgPool;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};
use tokio_util::sync::CancellationToken;

/// Closed while the demo is written again. Every request and every job holds a pass; closing waits until the passes
/// that were given out have ended, so that nothing writes into a half-emptied database.
#[derive(Default)]
pub struct Gate {
    closed: AtomicBool,
    passes: Arc<RwLock<()>>,
}

impl Gate {
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// A pass for one request or one job; None while the demo is rebuilt.
    pub async fn pass(&self) -> Option<OwnedRwLockReadGuard<()>> {
        if self.is_closed() {
            return None;
        }
        let pass = self.passes.clone().read_owned().await;
        (!self.is_closed()).then_some(pass)
    }

    /// Closes at once for new requests, then waits for the ones under way.
    pub async fn close(&self) -> OwnedRwLockWriteGuard<()> {
        self.closed.store(true, Ordering::Release);
        self.passes.clone().write_owned().await
    }

    pub fn open(&self) {
        self.closed.store(false, Ordering::Release);
    }
}

/// Why the story is written again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// There is no demo yet.
    Empty,
    /// A seed began and did not finish.
    HalfMade,
    /// The month turned: the story's open month is over.
    NewMonth,
    /// The story was written for another day, so it does not reach yesterday.
    OtherDay,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Current,
    Rebuild(Reason),
    /// The database holds data that the demo did not write: it is never emptied.
    NotDemo,
}

/// The row in `demo_state`.
#[derive(Clone, Copy, Debug)]
pub struct Written {
    pub story_day: NaiveDate,
    pub open_month: NaiveDate,
    pub finished: bool,
}

/// What to do with the demo, from its row (if any), whether the database holds a company, and today.
pub fn verdict(written: Option<Written>, has_data: bool, today: NaiveDate) -> Verdict {
    match written {
        None if has_data => Verdict::NotDemo,
        None => Verdict::Rebuild(Reason::Empty),
        Some(w) if !w.finished => Verdict::Rebuild(Reason::HalfMade),
        Some(w) if w.open_month != Period::of(today).start() => Verdict::Rebuild(Reason::NewMonth),
        Some(w) if w.story_day != today => Verdict::Rebuild(Reason::OtherDay),
        Some(_) => Verdict::Current,
    }
}

pub async fn read(db: &PgPool, today: NaiveDate) -> sqlx::Result<Verdict> {
    let written = sqlx::query!(r#"SELECT story_day, open_month, finished_at IS NOT NULL AS "finished!" FROM demo_state WHERE id = 1"#)
        .fetch_optional(db)
        .await?
        .map(|r| Written { story_day: r.story_day, open_month: r.open_month, finished: r.finished });
    let has_data = sqlx::query_scalar!(r#"SELECT EXISTS (SELECT 1 FROM company) AS "e!""#).fetch_one(db).await?;
    Ok(verdict(written, has_data, today))
}

/// Writes the story for `today` into an empty database: the row in `demo_state` first, so that a seed that stops
/// half-way is recognised, then the data, then the mark that it is finished.
pub async fn write(db: &PgPool, today: NaiveDate) -> anyhow::Result<()> {
    sqlx::query!(
        "INSERT INTO demo_state (id, story_day, open_month) VALUES (1, $1, $2)
         ON CONFLICT (id) DO UPDATE SET story_day = $1, open_month = $2, started_at = now(), finished_at = NULL",
        today,
        Period::of(today).start()
    )
    .execute(db)
    .await?;
    super::seed(db, today).await?;
    sqlx::query!("UPDATE demo_state SET finished_at = now() WHERE id = 1").execute(db).await?;
    Ok(())
}

/// Empties every table but the migrations' own, in one transaction. The audit log refuses TRUNCATE; its guard is
/// switched off for this statement only, and only here: the demo's log starts again with the demo.
async fn wipe(db: &PgPool) -> anyhow::Result<()> {
    let tables: Vec<String> = sqlx::query_scalar!(
        r#"SELECT quote_ident(tablename) AS "t!" FROM pg_tables WHERE schemaname = current_schema() AND tablename <> '_sqlx_migrations'"#
    )
    .fetch_all(db)
    .await?;
    let mut tx = db.begin().await?;
    sqlx::query("ALTER TABLE audit_log DISABLE TRIGGER audit_log_no_truncate").execute(&mut *tx).await?;
    sqlx::query(sqlx::AssertSqlSafe(format!("TRUNCATE {} RESTART IDENTITY CASCADE", tables.join(", ")))).execute(&mut *tx).await?;
    sqlx::query("ALTER TABLE audit_log ENABLE TRIGGER audit_log_no_truncate").execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

/// One writer of the demo at a time, also across processes (the server and the `seed` program).
const DEMO_LOCK: i64 = 7_240_117;

/// Empties the demo database and writes the story for `today`, unless another process has just done so. Refuses a
/// database that the demo did not write.
pub async fn rebuild(db: &PgPool, today: NaiveDate) -> anyhow::Result<()> {
    let mut lock = db.acquire().await?;
    sqlx::query("SELECT pg_advisory_lock($1)").bind(DEMO_LOCK).execute(&mut *lock).await?;
    let result = async {
        match read(db, today).await? {
            Verdict::Current => Ok(()),
            Verdict::NotDemo => anyhow::bail!("this database holds data that the demo did not write: the demo does not empty it"),
            Verdict::Rebuild(_) => {
                wipe(db).await?;
                write(db, today).await
            }
        }
    }
    .await;
    let _ = sqlx::query("SELECT pg_advisory_unlock($1)").bind(DEMO_LOCK).execute(&mut *lock).await;
    result
}

/// At start: what the demo needs before the first request is served. When it has to be written again, the gate is
/// closed before the server listens, so that nobody sees the old story in between.
pub async fn at_start(state: &AppState) -> Option<Reason> {
    match read(&state.db, state.config.today()).await {
        Ok(Verdict::Rebuild(reason)) => {
            state.gate.closed.store(true, Ordering::Release);
            Some(reason)
        }
        Ok(Verdict::NotDemo) => {
            tracing::error!("DEMO is on, but this database holds data that the demo did not write. It is left as it is.");
            None
        }
        Ok(Verdict::Current) => None,
        Err(e) => {
            tracing::error!(error = %e, "could not read the demo's state");
            None
        }
    }
}

async fn rebuild_now(state: &AppState, reason: Reason) {
    let started = Instant::now();
    tracing::info!(?reason, "writing the demo's story again");
    let all_passes = state.gate.close().await;
    match rebuild(&state.db, state.config.today()).await {
        Ok(()) => {
            state.gate.open();
            tracing::info!(seconds = started.elapsed().as_secs_f32(), "the demo is current");
        }
        // The gate stays closed: a half-made demo is not served. The next look tries again.
        Err(e) => tracing::error!(error = ?e, "the demo could not be written; trying again in a few minutes"),
    }
    drop(all_passes);
}

/// The night begins at 03:00 in the UAE: the quietest hour to write the story of the new day.
fn night_is_over(now_uae_hour: u32) -> bool {
    now_uae_hour >= 3
}

/// Runs beside the server while DEMO is on: writes the story at start if needed, then looks every few minutes.
pub async fn watch(state: AppState, first: Option<Reason>, stop: CancellationToken) {
    if let Some(reason) = first {
        rebuild_now(&state, reason).await;
    }
    loop {
        tokio::select! {
            () = stop.cancelled() => return,
            () = tokio::time::sleep(Duration::from_secs(300)) => {}
        }
        let verdict = match read(&state.db, state.config.today()).await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, "could not read the demo's state");
                continue;
            }
        };
        let due = match verdict {
            Verdict::Rebuild(Reason::OtherDay) => night_is_over(clock::uae(Utc::now()).hour()).then_some(Reason::OtherDay),
            Verdict::Rebuild(reason) => Some(reason),
            Verdict::Current | Verdict::NotDemo => None,
        };
        // A failed rebuild left the gate closed: try again even if the row now looks current.
        let due = due.or_else(|| state.gate.is_closed().then_some(Reason::HalfMade));
        if let Some(reason) = due {
            rebuild_now(&state, reason).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn the_story_is_written_again_when_it_no_longer_reaches_yesterday() {
        let today = d(2027, 3, 10);
        let written =
            |story_day: NaiveDate, finished: bool| Some(Written { story_day, open_month: Period::of(story_day).start(), finished });
        assert_eq!(verdict(None, false, today), Verdict::Rebuild(Reason::Empty));
        assert_eq!(verdict(None, true, today), Verdict::NotDemo, "data the demo did not write is never emptied");
        assert_eq!(verdict(written(today, false), true, today), Verdict::Rebuild(Reason::HalfMade));
        assert_eq!(verdict(written(today, true), true, today), Verdict::Current);
        assert_eq!(verdict(written(d(2027, 3, 9), true), true, today), Verdict::Rebuild(Reason::OtherDay));
        assert_eq!(verdict(written(d(2027, 2, 28), true), true, today), Verdict::Rebuild(Reason::NewMonth));
        assert_eq!(verdict(written(d(2027, 3, 11), true), true, today), Verdict::Rebuild(Reason::OtherDay), "a story of a later day");
        assert!(!night_is_over(2) && night_is_over(3) && night_is_over(23));
    }

    #[tokio::test]
    async fn the_gate_waits_for_requests_under_way_and_refuses_new_ones() {
        let gate = Arc::new(Gate::default());
        let pass = gate.pass().await.expect("open");
        let closing = {
            let gate = gate.clone();
            tokio::spawn(async move {
                let _all = gate.close().await;
                gate.open();
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(gate.is_closed());
        assert!(gate.pass().await.is_none(), "no new pass while closing");
        assert!(!closing.is_finished(), "closing waits for the pass under way");
        drop(pass);
        closing.await.unwrap();
        assert!(gate.pass().await.is_some());
    }
}
