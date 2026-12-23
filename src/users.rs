//! Accounts outside the demo. The API has no screen for them on purpose: the first one comes from the environment
//! while there is no user yet, and more are added on the server with `ratib-api user add` (see `main.rs`).

use crate::{audit, auth, config::FirstUser};
use anyhow::{Context, bail};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

const ROLES: [&str; 4] = ["hr", "finance", "employee", "auditor"];

/// One `@` with a name before it and a host after it, nothing that is not printed. Whether it exists, only a mail
/// can tell.
pub fn email_ok(email: &str) -> bool {
    let whole = email.len() <= 120 && !email.chars().any(|c| c.is_whitespace() || c.is_control());
    whole && email.split_once('@').is_some_and(|(name, host)| !name.is_empty() && !host.is_empty() && !host.contains('@'))
}

/// Adds an account. It belongs to the employee with the same email address, if there is one: with the role `employee`
/// there has to be, or the account could see nothing. The password is hashed with Argon2id; it needs 12 characters or more.
pub async fn add(db: &PgPool, email: &str, name: &str, password: &str, roles: &[String]) -> anyhow::Result<Uuid> {
    let email = email.trim().to_lowercase();
    if !email_ok(&email) {
        bail!("{email} is not an email address");
    }
    if password.chars().count() < 12 {
        bail!("the password needs at least 12 characters");
    }
    if roles.is_empty() || roles.iter().any(|r| !ROLES.contains(&r.as_str())) {
        bail!("roles are a list of hr, finance, employee and auditor");
    }
    let name = name.trim();
    if !(2..=120).contains(&name.chars().count()) {
        bail!("the name needs 2 to 120 characters");
    }
    let employee = sqlx::query!("SELECT id, name_ar FROM employees WHERE lower(email) = $1", email).fetch_optional(db).await?;
    if employee.is_none() && roles.iter().any(|r| r == "employee") {
        bail!("no employee has the address {email}: add the person in the web app first, or leave the role `employee` out");
    }
    let (employee, name_ar) = employee.map(|e| (e.id, e.name_ar)).unzip();
    let hash = auth::hash_password(password.to_owned()).await?;
    let id = Uuid::now_v7();
    let mut tx = db.begin().await?;
    sqlx::query!(
        "INSERT INTO users (id, email, name, name_ar, roles, employee_id, password_hash) VALUES ($1, $2, $3, $4, $5, $6, $7)",
        id,
        email,
        name,
        name_ar.as_deref().unwrap_or(name),
        roles,
        employee,
        hash
    )
    .execute(&mut *tx)
    .await
    .context("the account could not be added (is the email in use?)")?;
    audit::system(&mut *tx, "user.add", "user", &id.to_string(), None, json!({ "roles": roles })).await?;
    tx.commit().await?;
    Ok(id)
}

/// With the demo off, a database without any user gets the account of FIRST_USER_EMAIL / FIRST_USER_PASSWORD.
/// Without them nobody could ever sign in, which the log says once at start.
pub async fn first_user(db: &PgPool, first: Option<&FirstUser>) -> anyhow::Result<()> {
    let any = sqlx::query_scalar!(r#"SELECT EXISTS (SELECT 1 FROM users) AS "e!""#).fetch_one(db).await?;
    if any {
        return Ok(());
    }
    match first {
        Some(f) => {
            add(db, &f.email, &f.name, &f.password, &f.roles).await?;
            tracing::info!(email = %f.email, "the first account was made from FIRST_USER_EMAIL");
        }
        None => tracing::warn!(
            "there is no account and the demo is off: set FIRST_USER_EMAIL and FIRST_USER_PASSWORD, or run `ratib-api user add`"
        ),
    }
    Ok(())
}
