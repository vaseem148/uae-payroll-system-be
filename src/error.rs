use axum::{
    Json,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use utoipa::ToSchema;

/// RFC 9457 problem details. `code` is stable and is what the web app translates.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct Problem {
    #[serde(rename = "type")]
    pub kind: String,
    pub title: String,
    pub status: u16,
    pub code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// Row-level or field-level problems, for imports and WPS files.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<serde_json::Value>,
}

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("{} {}", .0.code, .0.detail.as_deref().unwrap_or_default())]
    Problem(Box<Problem>),
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

pub type Result<T, E = AppError> = std::result::Result<T, E>;

impl AppError {
    pub fn new(status: StatusCode, code: &str, detail: impl Into<String>) -> Self {
        Self::Problem(Box::new(Problem {
            kind: format!("urn:ratib:problem:{code}"),
            title: status.canonical_reason().unwrap_or("Error").to_owned(),
            status: status.as_u16(),
            code: code.to_owned(),
            detail: Some(detail.into()),
            field: None,
            problems: Vec::new(),
        }))
    }

    pub fn invalid(field: &str, detail: impl Into<String>) -> Self {
        let mut e = Self::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid", detail);
        if let Self::Problem(p) = &mut e {
            p.field = Some(field.to_owned());
        }
        e
    }

    pub fn with_problems(mut self, problems: Vec<serde_json::Value>) -> Self {
        if let Self::Problem(p) = &mut self {
            p.problems = problems;
        }
        self
    }

    /// Names the field of the request that the problem is about.
    pub fn at(mut self, field: Option<String>) -> Self {
        if let Self::Problem(p) = &mut self {
            p.field = field;
        }
        self
    }

    pub fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "unauthorized", "Sign in to continue.")
    }

    pub fn forbidden() -> Self {
        Self::new(StatusCode::FORBIDDEN, "forbidden", "Your role does not allow this.")
    }

    /// Also the answer for things that exist but are not the caller's: existence is information too.
    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", "There is nothing here, or it is not yours to see.")
    }

    pub fn conflict(code: &str, detail: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, code, detail)
    }

    pub fn locked() -> Self {
        Self::new(StatusCode::LOCKED, "locked", "This payroll run is locked. Corrections go into the next run.")
    }

    /// While the demo writes its story again (see `demo::fresh`).
    pub fn rebuilding() -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, "demo_rebuilding", "The demo is being reset with today's story. Back in a minute.")
    }

    pub fn problem(&self) -> Problem {
        match self {
            Self::Problem(p) => (**p).clone(),
            Self::Internal(e) if database_is_away(e) => Problem {
                kind: "urn:ratib:problem:unavailable".into(),
                title: "Service Unavailable".into(),
                status: 503,
                code: "unavailable".into(),
                detail: Some("The database does not answer at the moment. Try again shortly.".into()),
                field: None,
                problems: Vec::new(),
            },
            Self::Internal(_) => Problem {
                kind: "urn:ratib:problem:internal".into(),
                title: "Internal Server Error".into(),
                status: 500,
                code: "internal".into(),
                detail: Some("Something went wrong on our side. Try again in a moment.".into()),
                field: None,
                problems: Vec::new(),
            },
        }
    }
}

/// No connection to the database: it sleeps, starts again or is full. Nothing is wrong with the request.
fn database_is_away(e: &anyhow::Error) -> bool {
    matches!(e.downcast_ref(), Some(sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed | sqlx::Error::Io(_)))
}

/// The column of a constraint that has PostgreSQL's own name for it: `employees_branch_id_fkey` is about `branch_id`.
/// It is the name of the field in the request too.
fn column(db: &dyn sqlx::error::DatabaseError) -> Option<String> {
    let of_table = db.constraint()?.strip_prefix(db.table()?)?.strip_prefix('_')?;
    ["_fkey", "_key", "_check"].iter().find_map(|end| of_table.strip_suffix(end)).map(str::to_owned)
}

impl From<sqlx::Error> for AppError {
    fn from(e: sqlx::Error) -> Self {
        let Some(db) = e.as_database_error() else { return Self::Internal(e.into()) };
        let message = db.message().to_owned();
        match db.code().as_deref() {
            // Raised by the triggers in the migration: the database refuses even hand-written SQL.
            Some("RT403") => Self::new(StatusCode::FORBIDDEN, "immutable", message),
            Some("RT409") => Self::conflict("wrong_step", message),
            Some("RT423") => Self::new(StatusCode::LOCKED, "locked", message),
            Some("23514") if db.constraint() == Some("approver_is_someone_else") => Self::new(
                StatusCode::FORBIDDEN,
                "maker_checker",
                "The person who prepared this run cannot approve it. Another finance approver has to.",
            ),
            // Two requests that do the same thing at the same moment: the database lets one of them through.
            Some("23505") => match db.constraint() {
                Some("imports_once") => Self::conflict("imported_before", "This file was imported already, or is waiting in the queue."),
                Some("pay_items_once") => Self::conflict("duplicate", "This one-off item is in this month already."),
                Some("advances_employee_id_first_period_key") => {
                    Self::conflict("duplicate", "This person has an advance that starts in that month already.")
                }
                Some("time_entries_employee_id_work_date_kind_key") => {
                    Self::conflict("duplicate", "There is a time entry of this kind for this day already.")
                }
                _ => Self::conflict("duplicate", "This already exists.").at(column(db)),
            },
            // The limits of the database are the last line: the handlers check the same limits first.
            Some("23514" | "22001" | "22003" | "22007" | "22008") => {
                tracing::warn!(error = %message, "the database refused a value that the handler let through");
                Self::invalid(&column(db).unwrap_or_else(|| "value".into()), "A value is outside its limits.")
            }
            Some("23503") => {
                Self::invalid(&column(db).unwrap_or_else(|| "reference".into()), "This refers to something that does not exist.")
            }
            // PostgreSQL keeps no NUL character, neither in text nor in JSON. Nobody types one: it comes from a file in
            // another encoding (UTF-16) or from an attack.
            Some("22021" | "22P05") => Self::invalid("value", "A text holds a character that cannot be stored."),
            Some("40001" | "40P01") => Self::conflict("busy", "Somebody else changed this at the same moment. Try again."),
            _ => Self::Internal(e.into()),
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        if let Self::Internal(e) = &self {
            tracing::error!(error = ?e, "request failed");
        }
        let problem = self.problem();
        let status = StatusCode::from_u16(problem.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut response = (status, Json(problem)).into_response();
        response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/problem+json"));
        if status == StatusCode::SERVICE_UNAVAILABLE {
            response.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("20"));
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_database_that_is_away_is_not_an_error_of_ours() {
        let status = |e: sqlx::Error| AppError::from(e).problem().status;
        assert_eq!(status(sqlx::Error::PoolTimedOut), 503);
        assert_eq!(status(sqlx::Error::Io(std::io::ErrorKind::ConnectionReset.into())), 503);
        assert_eq!(status(sqlx::Error::RowNotFound), 500);
    }
}
