//! Signing in and out, the one-click demo sign-in, and who the caller is.

use crate::{
    app::{AppState, ClientIp},
    audit,
    auth::{self, Caller, Role, Session},
    error::{AppError, Problem, Result},
    http::Json,
};
use axum::{extract::State, http::StatusCode};
use axum_extra::extract::CookieJar;
use chrono::{DateTime, NaiveDate, Utc};
use ratib_engine::Text;
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use uuid::Uuid;

const WINDOW: i32 = 15 * 60;
const TRIES_PER_ACCOUNT: i32 = 8;
const TRIES_PER_ADDRESS: i32 = 40;

#[derive(Serialize, ToSchema)]
pub struct MeEmployee {
    pub id: Uuid,
    pub employee_no: String,
    pub name: Text,
    pub job_title: Text,
    pub department: Text,
    pub branch: Text,
    pub join_date: NaiveDate,
    pub manager: Option<Text>,
    /// People who report to this employee: they approve their leave.
    pub team_size: i64,
}

#[derive(Serialize, ToSchema)]
pub struct Me {
    pub id: Uuid,
    pub email: String,
    pub name: Text,
    pub roles: Vec<Role>,
    pub employee: Option<MeEmployee>,
}

#[derive(Serialize, ToSchema)]
pub struct SignedIn {
    pub access_token: String,
    pub expires_at: DateTime<Utc>,
    pub me: Me,
}

async fn me_of(state: &AppState, user: Uuid) -> Result<Me> {
    let db = &state.db;
    let u = sqlx::query!("SELECT email, name, name_ar, roles, employee_id FROM users WHERE id = $1", user)
        .fetch_optional(db)
        .await?
        .ok_or_else(AppError::unauthorized)?;
    let employee = match u.employee_id {
        None => None,
        Some(id) => {
            let e = sqlx::query!(
                r#"SELECT e.employee_no, e.name, e.name_ar, e.job_title, e.job_title_ar, d.name AS dept, d.name_ar AS dept_ar,
                          b.name AS branch, b.name_ar AS branch_ar, e.join_date, m.name AS "manager?", m.name_ar AS "manager_ar?",
                          (SELECT count(*) FROM employees t WHERE t.manager_id = e.id AND (t.last_day IS NULL OR t.last_day >= $2)) AS "team!"
                     FROM employees e JOIN departments d ON d.id = e.department_id JOIN branches b ON b.id = e.branch_id
                     LEFT JOIN employees m ON m.id = e.manager_id WHERE e.id = $1"#,
                id,
                state.config.today()
            )
            .fetch_one(db)
            .await?;
            Some(MeEmployee {
                id,
                employee_no: e.employee_no,
                name: Text::new(e.name, e.name_ar),
                job_title: Text::new(e.job_title, e.job_title_ar),
                department: Text::new(e.dept, e.dept_ar),
                branch: Text::new(e.branch, e.branch_ar),
                join_date: e.join_date,
                manager: e.manager.zip(e.manager_ar).map(|(en, ar)| Text::new(en, ar)),
                team_size: e.team,
            })
        }
    };
    Ok(Me {
        id: user,
        email: u.email,
        name: Text::new(u.name, u.name_ar),
        roles: u.roles.iter().filter_map(|r| Role::parse(r)).collect(),
        employee,
    })
}

type SignedInResponse = Result<(CookieJar, Json<SignedIn>)>;

async fn signed_in(state: &AppState, jar: CookieJar, session: Session) -> SignedInResponse {
    let me = me_of(state, session.user).await?;
    let (access_token, expires_at) = auth::access_token(&state.config, session.user, session.family)?;
    let cookie = auth::refresh_cookie(&state.config, session.refresh);
    Ok((jar.add(cookie), Json(SignedIn { access_token, expires_at, me })))
}

#[derive(Deserialize, ToSchema)]
pub struct Login {
    #[schema(max_length = 200)]
    email: String,
    #[schema(max_length = 200)]
    password: String,
}

/// Signs in. The refresh token arrives as an httpOnly cookie.
#[utoipa::path(post, path = "/api/auth/login", tag = "session", request_body = Login,
    responses((status = 200, body = SignedIn), (status = 401, body = Problem), (status = 429, body = Problem)))]
pub async fn login(State(state): State<AppState>, ClientIp(ip): ClientIp, jar: CookieJar, Json(login): Json<Login>) -> SignedInResponse {
    let email = login.email.trim().to_lowercase();
    if email.len() > 200 || login.password.chars().count() > 200 {
        return Err(AppError::invalid("email", "Too long."));
    }
    // Counted before the password is looked at: otherwise many guesses at the same moment would all pass.
    let keys = [(format!("login:{ip}:{email}"), TRIES_PER_ACCOUNT), (format!("login:{ip}"), TRIES_PER_ADDRESS)];
    for (key, limit) in &keys {
        if auth::count_attempt(&state.db, key, WINDOW).await? > *limit {
            return Err(auth::too_many());
        }
    }
    let account = sqlx::query!("SELECT id, password_hash FROM users WHERE lower(email) = $1 AND disabled_at IS NULL", email)
        .fetch_optional(&state.db)
        .await?;
    let (id, hash) = account.map(|a| (a.id, a.password_hash)).unzip();
    let valid = auth::verify_password(login.password, hash).await?;
    let Some(user) = id.filter(|_| valid) else {
        return Err(AppError::new(StatusCode::UNAUTHORIZED, "wrong_password", "Email or password is not right."));
    };
    for (key, _) in &keys {
        auth::forgive_attempt(&state.db, key).await?;
    }
    let session = auth::start_session(&state.db, &state.config, user).await?;
    let caller = auth::caller_by_id(&mut *state.db.acquire().await?, user).await?;
    audit::record(&state.db, &caller, "auth.login", "user", &user.to_string(), None, json!({})).await?;
    signed_in(&state, jar, session).await
}

#[derive(Deserialize, ToSchema)]
pub struct Demo {
    role: Role,
}

pub fn demo_email(role: Role) -> &'static str {
    match role {
        Role::Hr => "aisha.rahman@qandeel.demo",
        Role::Finance => "omar.haddad@qandeel.demo",
        Role::Employee => "priya.nair@qandeel.demo",
        Role::Auditor => "daniel.okafor@audit.demo",
    }
}

/// One click, one role: HR, finance approver, employee or auditor. Only on a demo server.
#[utoipa::path(post, path = "/api/auth/demo", tag = "session", request_body = Demo,
    responses((status = 200, body = SignedIn), (status = 404, body = Problem), (status = 429, body = Problem)))]
pub async fn demo(State(state): State<AppState>, ClientIp(ip): ClientIp, jar: CookieJar, Json(demo): Json<Demo>) -> SignedInResponse {
    if !state.config.demo {
        return Err(AppError::not_found());
    }
    if auth::count_attempt(&state.db, &format!("demo:{ip}"), WINDOW).await? > 60 {
        return Err(auth::too_many());
    }
    let user = sqlx::query_scalar!("SELECT id FROM users WHERE email = $1 AND disabled_at IS NULL", demo_email(demo.role))
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    let session = auth::start_session(&state.db, &state.config, user).await?;
    let caller = auth::caller_by_id(&mut *state.db.acquire().await?, user).await?;
    audit::record(&state.db, &caller, "auth.demo", "user", &user.to_string(), None, json!({ "role": demo.role })).await?;
    signed_in(&state, jar, session).await
}

/// A new access token for the refresh cookie. The cookie is exchanged too.
#[utoipa::path(post, path = "/api/auth/refresh", tag = "session", responses((status = 200, body = SignedIn), (status = 401, body = Problem)))]
pub async fn refresh(State(state): State<AppState>, jar: CookieJar) -> SignedInResponse {
    let token = jar.get(auth::REFRESH_COOKIE).map(|c| c.value().to_owned()).ok_or_else(AppError::unauthorized)?;
    let session = auth::rotate(&state.db, &state.config, &token).await?;
    signed_in(&state, jar, session).await
}

/// Ends this sign-in. Other devices stay signed in.
#[utoipa::path(post, path = "/api/auth/logout", tag = "session", responses((status = 204)))]
pub async fn logout(State(state): State<AppState>, jar: CookieJar) -> Result<(CookieJar, StatusCode)> {
    if let Some(cookie) = jar.get(auth::REFRESH_COOKIE) {
        auth::end_session(&state.db, cookie.value()).await?;
    }
    Ok((jar.add(auth::refresh_cookie(&state.config, String::new())), StatusCode::NO_CONTENT))
}

/// The caller, with roles and their own employee record.
#[utoipa::path(get, path = "/api/me", tag = "session", security(("bearer" = [])), responses((status = 200, body = Me), (status = 401, body = Problem)))]
pub async fn me(State(state): State<AppState>, caller: Caller) -> Result<Json<Me>> {
    Ok(Json(me_of(&state, caller.id).await?))
}
