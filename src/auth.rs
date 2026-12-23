//! Passwords, access tokens, the refresh token that lives in a cookie, and who may do what.

use crate::{
    app::AppState,
    config::Config,
    error::{AppError, Result},
};
use anyhow::anyhow;
use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use axum::{
    extract::FromRequestParts,
    http::{StatusCode, header, request::Parts},
};
use axum_extra::extract::cookie::{Cookie, SameSite};
use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use rand::RngExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use tokio::sync::Semaphore;
use utoipa::ToSchema;
use uuid::Uuid;

pub const REFRESH_COOKIE: &str = "ratib_refresh";

/// Argon2id takes 19 MB for each password. Four at a time keeps a small server alive.
static HASHING: Semaphore = Semaphore::const_new(4);

pub async fn hash_password(password: String) -> Result<String> {
    let _turn = HASHING.acquire().await.map_err(|e| anyhow!(e))?;
    tokio::task::spawn_blocking(move || {
        Argon2::default().hash_password(password.as_bytes()).map(|h| h.to_string()).map_err(|e| anyhow!("argon2: {e}"))
    })
    .await
    .map_err(|e| anyhow!(e))?
    .map_err(Into::into)
}

/// A hash that no password matches, made once with the same settings as real ones.
static NOBODY: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| Argon2::default().hash_password(random_token().as_bytes()).map(|h| h.to_string()).unwrap_or_default());

/// `stored: None` does the same work for an account that does not exist, so that the time of the answer tells nothing.
pub async fn verify_password(password: String, stored: Option<String>) -> Result<bool> {
    let _turn = HASHING.acquire().await.map_err(|e| anyhow!(e))?;
    tokio::task::spawn_blocking(move || {
        let known = stored.is_some();
        let stored = stored.unwrap_or_else(|| NOBODY.clone());
        let matches = PasswordHash::new(&stored).is_ok_and(|hash| Argon2::default().verify_password(password.as_bytes(), &hash).is_ok());
        known && matches
    })
    .await
    .map_err(|e| anyhow!(e).into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Prepares payroll: people, contracts, inputs, calculation.
    Hr,
    /// Approves and pays. Never the same person as the one who prepared the run.
    Finance,
    /// Sees their own payslips, leave and letters.
    Employee,
    /// Reads everything, changes nothing.
    Auditor,
}

impl Role {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "hr" => Some(Self::Hr),
            "finance" => Some(Self::Finance),
            "employee" => Some(Self::Employee),
            "auditor" => Some(Self::Auditor),
            _ => None,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::Hr => "hr",
            Self::Finance => "finance",
            Self::Employee => "employee",
            Self::Auditor => "auditor",
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Claims {
    pub sub: Uuid,
    /// Family of the refresh token: signing out ends this device's tokens only.
    pub sid: Uuid,
    pub iat: i64,
    pub exp: i64,
}

pub fn access_token(config: &Config, user: Uuid, session: Uuid) -> Result<(String, DateTime<Utc>)> {
    let now = Utc::now();
    let expires = now + config.access_ttl;
    let claims = Claims { sub: user, sid: session, iat: now.timestamp(), exp: expires.timestamp() };
    let key = EncodingKey::from_secret(&config.jwt_secret).map_err(|e| anyhow!(e))?;
    let token = encode(&Header::new(Algorithm::HS256), &claims, &key).map_err(|e| anyhow!(e))?;
    Ok((token, expires))
}

pub fn read_access_token(config: &Config, token: &str) -> Result<Claims> {
    let mut rules = Validation::new(Algorithm::HS256);
    rules.leeway = 5;
    let key = DecodingKey::from_secret(&config.jwt_secret).map_err(|e| anyhow!(e))?;
    decode::<Claims>(token, &key, &rules).map(|t| t.claims).map_err(|_| AppError::unauthorized())
}

/// The signed-in caller of a request, with roles read from the database: a token may be older than a change.
#[derive(Debug, Clone)]
pub struct Caller {
    pub id: Uuid,
    pub session: Uuid,
    pub name: String,
    pub roles: Vec<Role>,
    /// The employee record of the caller, when the caller is also on the payroll.
    pub employee_id: Option<Uuid>,
}

impl Caller {
    pub fn is(&self, role: Role) -> bool {
        self.roles.contains(&role)
    }

    /// Passes when the caller has any of `roles`.
    pub fn need(&self, roles: &[Role]) -> Result<()> {
        if roles.iter().any(|r| self.is(*r)) { Ok(()) } else { Err(AppError::forbidden()) }
    }

    /// HR, finance and auditors see other people's pay; employees only their own.
    pub fn is_staff(&self) -> bool {
        self.is(Role::Hr) || self.is(Role::Finance) || self.is(Role::Auditor)
    }

    pub fn role_label(&self) -> String {
        self.roles.iter().map(|r| r.code()).collect::<Vec<_>>().join("+")
    }

    pub fn owns(&self, employee: Uuid) -> bool {
        self.employee_id == Some(employee)
    }
}

impl FromRequestParts<AppState> for Caller {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self> {
        let token = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .ok_or_else(AppError::unauthorized)?;
        let claims = read_access_token(&state.config, token)?;
        let user = sqlx::query!(
            r#"SELECT u.name, u.roles, u.employee_id FROM users u
                WHERE u.id = $1 AND u.disabled_at IS NULL
                  AND NOT EXISTS (SELECT 1 FROM refresh_tokens t WHERE t.family = $2 AND t.revoked_at IS NOT NULL)"#,
            claims.sub,
            claims.sid
        )
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(AppError::unauthorized)?;
        Ok(Self {
            id: claims.sub,
            session: claims.sid,
            name: user.name,
            roles: user.roles.iter().filter_map(|r| Role::parse(r)).collect(),
            employee_id: user.employee_id,
        })
    }
}

pub fn random_token() -> String {
    BASE64_URL_SAFE_NO_PAD.encode(rand::rng().random::<[u8; 32]>())
}

pub fn token_hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

pub struct Session {
    pub user: Uuid,
    pub family: Uuid,
    pub refresh: String,
}

pub async fn start_session(db: &PgPool, config: &Config, user: Uuid) -> Result<Session> {
    let family = Uuid::now_v7();
    let refresh = random_token();
    insert_refresh(db, config, family, user, &refresh).await?;
    Ok(Session { user, family, refresh })
}

async fn insert_refresh(db: impl sqlx::PgExecutor<'_>, config: &Config, family: Uuid, user: Uuid, token: &str) -> Result<()> {
    let expires = Utc::now() + config.refresh_ttl;
    sqlx::query!(
        "INSERT INTO refresh_tokens (id, family, user_id, token_hash, expires_at) VALUES ($1, $2, $3, $4, $5)",
        Uuid::now_v7(),
        family,
        user,
        token_hash(token),
        expires
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Exchanges a refresh token for a new one. A token that was used before still works for `refresh_grace`: two tabs
/// that reload at the same moment both send the same cookie, and neither may sign the user out. After that, a
/// second use means that somebody copied it, and the whole family is closed.
pub async fn rotate(db: &PgPool, config: &Config, token: &str) -> Result<Session> {
    let mut tx = db.begin().await?;
    let row = sqlx::query!(
        r#"SELECT t.id, t.family, t.user_id, t.expires_at < now() AS "expired!", t.revoked_at IS NOT NULL AS "revoked!",
                  extract(epoch FROM clock_timestamp() - t.used_at)::float8 AS used_ago,
                  u.disabled_at IS NOT NULL AS "disabled!"
             FROM refresh_tokens t JOIN users u ON u.id = t.user_id
            WHERE t.token_hash = $1 FOR UPDATE OF t"#,
        token_hash(token)
    )
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(AppError::unauthorized)?;
    if row.expired || row.revoked || row.disabled {
        return Err(AppError::unauthorized());
    }
    match row.used_ago {
        Some(ago) if ago > config.refresh_grace.as_secs_f64() => {
            sqlx::query!("UPDATE refresh_tokens SET revoked_at = now() WHERE family = $1 AND revoked_at IS NULL", row.family)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            tracing::warn!(user = %row.user_id, family = %row.family, "a used refresh token came back, session closed");
            return Err(AppError::unauthorized());
        }
        Some(_) => {}
        None => {
            sqlx::query!("UPDATE refresh_tokens SET used_at = clock_timestamp() WHERE id = $1", row.id).execute(&mut *tx).await?;
        }
    }
    let refresh = random_token();
    insert_refresh(&mut *tx, config, row.family, row.user_id, &refresh).await?;
    tx.commit().await?;
    Ok(Session { user: row.user_id, family: row.family, refresh })
}

pub async fn end_session(db: &PgPool, token: &str) -> Result<()> {
    sqlx::query!(
        "UPDATE refresh_tokens SET revoked_at = now()
          WHERE family = (SELECT family FROM refresh_tokens WHERE token_hash = $1) AND revoked_at IS NULL",
        token_hash(token)
    )
    .execute(db)
    .await?;
    Ok(())
}

/// httpOnly, path `/api/auth`, SameSite=Lax: the web app calls through its own origin, so the cookie is first-party.
pub fn refresh_cookie(config: &Config, value: String) -> Cookie<'static> {
    let max_age = if value.is_empty() { 0 } else { config.refresh_ttl.as_secs() as i64 };
    let secure = config.web_origins.iter().any(|o| o.starts_with("https://"));
    let mut cookie = Cookie::new(REFRESH_COOKIE, value);
    cookie.set_http_only(true);
    cookie.set_secure(secure);
    cookie.set_same_site(SameSite::Lax);
    cookie.set_path("/api/auth");
    cookie.set_max_age(time::Duration::seconds(max_age));
    cookie
}

/// Counts in the database, so that the limit holds for all server processes together.
pub async fn count_attempt(db: &PgPool, key: &str, window_seconds: i32) -> Result<i32> {
    Ok(sqlx::query_scalar!(
        r#"INSERT INTO rate_limits AS r (key, window_start, hits) VALUES ($1, now(), 1)
           ON CONFLICT (key) DO UPDATE SET
             hits = CASE WHEN r.window_start < now() - make_interval(secs => $2) THEN 1 ELSE r.hits + 1 END,
             window_start = CASE WHEN r.window_start < now() - make_interval(secs => $2) THEN now() ELSE r.window_start END
           RETURNING hits"#,
        key,
        f64::from(window_seconds)
    )
    .fetch_one(db)
    .await?)
}

/// Takes an attempt back that turned out to be right.
pub async fn forgive_attempt(db: &PgPool, key: &str) -> Result<()> {
    sqlx::query!("UPDATE rate_limits SET hits = hits - 1 WHERE key = $1 AND hits > 0", key).execute(db).await?;
    Ok(())
}

/// Sessions that ran out and old counters. A closed session keeps its rows until they run out: its access tokens are
/// refused because of them.
pub async fn remove_expired(db: &PgPool) -> Result<()> {
    sqlx::query!("DELETE FROM refresh_tokens WHERE expires_at < now() - interval '1 day'").execute(db).await?;
    sqlx::query!("DELETE FROM rate_limits WHERE window_start < now() - interval '1 day'").execute(db).await?;
    Ok(())
}

pub fn too_many() -> AppError {
    AppError::new(StatusCode::TOO_MANY_REQUESTS, "too_many_attempts", "Too many attempts. Wait a few minutes and try again.")
}

/// A user as a caller, for work done later on their behalf (an import applied by a worker). A switched-off account
/// is nobody any more.
pub async fn caller_by_id(db: &mut sqlx::PgConnection, id: Uuid) -> Result<Caller> {
    let u = sqlx::query!("SELECT name, roles, employee_id FROM users WHERE id = $1 AND disabled_at IS NULL", id)
        .fetch_optional(&mut *db)
        .await?
        .ok_or_else(AppError::not_found)?;
    Ok(Caller {
        id,
        session: Uuid::nil(),
        name: u.name,
        roles: u.roles.iter().filter_map(|r| Role::parse(r)).collect(),
        employee_id: u.employee_id,
    })
}
