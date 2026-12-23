//! The audit log. Every row is hashed with the hash of the row before it (see `audit_append` in the migration),
//! so a row changed, removed or swapped afterwards breaks the chain at that row. The end of the chain is kept apart
//! (`audit_head`), so the newest rows cannot go missing either. Updates and deletes are refused by a trigger.

use crate::{auth::Caller, error::Result};
use serde_json::Value;
use sqlx::PgExecutor;
use uuid::Uuid;

pub async fn record(
    db: impl PgExecutor<'_>,
    caller: &Caller,
    action: &str,
    entity: &str,
    entity_id: &str,
    subject: Option<Uuid>,
    details: Value,
) -> Result<i64> {
    let seq = sqlx::query_scalar!(
        r#"SELECT audit_append($1, $2, $3, $4, $5, $6, $7, $8) AS "seq!""#,
        caller.id,
        caller.name,
        caller.role_label(),
        action,
        entity,
        entity_id,
        subject,
        details
    )
    .fetch_one(db)
    .await?;
    Ok(seq)
}

/// Things that Ratib does by itself: the demo seed, the job workers.
pub async fn system(
    db: impl PgExecutor<'_>,
    action: &str,
    entity: &str,
    entity_id: &str,
    subject: Option<Uuid>,
    details: Value,
) -> Result<i64> {
    let seq = sqlx::query_scalar!(
        r#"SELECT audit_append(NULL, 'Ratib', 'system', $1, $2, $3, $4, $5) AS "seq!""#,
        action,
        entity,
        entity_id,
        subject,
        details
    )
    .fetch_one(db)
    .await?;
    Ok(seq)
}

/// A salary was shown to somebody who is not its owner. `subject` is None when many people's pay was shown at once
/// (a register, a run): `details` says what and how many.
pub async fn salary_read(
    db: impl PgExecutor<'_>,
    caller: &Caller,
    entity: &str,
    entity_id: &str,
    subject: Option<Uuid>,
    details: Value,
) -> Result<()> {
    if subject.is_some_and(|s| caller.owns(s)) {
        return Ok(());
    }
    record(db, caller, "salary.read", entity, entity_id, subject, details).await?;
    Ok(())
}
