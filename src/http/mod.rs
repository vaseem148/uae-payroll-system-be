//! The REST API. Every handler is in the OpenAPI document at `/api/openapi.json`, which the web app's typed client
//! is generated from.

pub mod admin;
pub mod payroll;
pub mod people;
pub mod session;
pub mod undo;

use crate::error::AppError;
use axum::{
    extract::{
        FromRequest, FromRequestParts, Request,
        rejection::{JsonRejection, PathRejection, QueryRejection},
    },
    http::{HeaderValue, header, request::Parts},
    response::{IntoResponse, Response},
};
use serde::{Serialize, de::DeserializeOwned};
use utoipa::ToSchema;
use uuid::Uuid;

/// A JSON body. A body that does not fit its type is answered like every other problem (422, `application/problem+json`,
/// with the reason), not with the framework's plain text, so the web app can show what was wrong.
pub struct Json<T>(pub T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for Json<T> {
    type Rejection = AppError;

    async fn from_request(req: Request, state: &S) -> Result<Self, AppError> {
        match axum::Json::<T>::from_request(req, state).await {
            Ok(axum::Json(value)) => Ok(Self(value)),
            Err(rejection) => Err(json_problem(&rejection)),
        }
    }
}

impl<T: Serialize> IntoResponse for Json<T> {
    fn into_response(self) -> Response {
        axum::Json(self.0).into_response()
    }
}

fn json_problem(rejection: &JsonRejection) -> AppError {
    let text = rejection.body_text();
    // serde_path_to_error names the field first: "Failed to deserialize the JSON body into the target type: amount: ...".
    let detail = text.split_once("target type: ").map_or(text.as_str(), |(_, rest)| rest).to_owned();
    let field = detail.split_once(": ").map(|(f, _)| f.to_owned()).filter(|f| !f.contains(' ')).unwrap_or_else(|| "body".to_owned());
    match rejection {
        JsonRejection::BytesRejection(r) if r.status() == axum::http::StatusCode::PAYLOAD_TOO_LARGE => {
            AppError::new(axum::http::StatusCode::PAYLOAD_TOO_LARGE, "too_large", "The request is larger than 3 MB.")
        }
        JsonRejection::MissingJsonContentType(_) => AppError::new(
            axum::http::StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "json_expected",
            "Send the body as JSON with Content-Type: application/json.",
        ),
        _ => AppError::invalid(&field, detail),
    }
}

/// Query parameters, with problems answered as 422 problems naming the parameter.
pub struct Query<T>(pub T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequestParts<S> for Query<T> {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, AppError> {
        match axum::extract::Query::<T>::from_request_parts(parts, state).await {
            Ok(axum::extract::Query(value)) => Ok(Self(value)),
            Err(rejection) => Err(query_problem(&rejection)),
        }
    }
}

fn query_problem(rejection: &QueryRejection) -> AppError {
    let text = rejection.body_text();
    let detail = text.split_once("query string: ").map_or(text.as_str(), |(_, rest)| rest).to_owned();
    AppError::invalid("query", detail)
}

/// Path parameters (ids). A malformed id cannot name anything, so it is answered as "not found".
pub struct Path<T>(pub T);

impl<T: DeserializeOwned + Send, S: Send + Sync> FromRequestParts<S> for Path<T> {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, AppError> {
        match axum::extract::Path::<T>::from_request_parts(parts, state).await {
            Ok(axum::extract::Path(value)) => Ok(Self(value)),
            Err(PathRejection::FailedToDeserializePathParams(_)) => Err(AppError::not_found()),
            Err(rejection) => Err(AppError::Internal(anyhow::anyhow!("path: {}", rejection.body_text()))),
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct Created {
    pub id: Uuid,
}

/// A download with its file name. The name is ours (never the user's input), so it needs no escaping beyond quotes.
pub fn attachment(content_type: &'static str, file_name: &str, body: Vec<u8>) -> Response {
    let safe: String = file_name.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')).collect();
    let mut response = body.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{safe}\"")) {
        headers.insert(header::CONTENT_DISPOSITION, v);
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    response
}

/// Largest amount of one pay component, item or advance: AED 1,000,000. The same limit is in the database.
pub const MAX_AMOUNT: u32 = 1_000_000;

/// Reads an amount the way it is written: digits, then maybe a dot and one or two decimals ("1250.50"). A JSON
/// number is refused, because a float is not exact, and so are "1,250.50" and "1250,5": a comma could mean either.
pub fn parse_money(s: &str) -> Option<rust_decimal::Decimal> {
    let (int, frac) = match s.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (s, None),
    };
    let digits = |p: &str, max: usize| !p.is_empty() && p.len() <= max && p.bytes().all(|b| b.is_ascii_digit());
    if !digits(int, 9) || frac.is_some_and(|f| !digits(f, 2)) {
        return None;
    }
    s.parse().ok()
}

/// serde: an amount as a string, see [`parse_money`].
pub fn money<'de, D: serde::Deserializer<'de>>(d: D) -> Result<rust_decimal::Decimal, D::Error> {
    use serde::Deserialize;
    let s = String::deserialize(d)?;
    parse_money(s.trim()).ok_or_else(|| serde::de::Error::custom("an amount like \"1250.50\": digits, a dot, at most two decimals"))
}

/// serde: an optional amount as a string, see [`parse_money`].
pub fn money_opt<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<rust_decimal::Decimal>, D::Error> {
    use serde::Deserialize;
    match Option::<String>::deserialize(d)? {
        None => Ok(None),
        Some(s) => parse_money(s.trim())
            .map(Some)
            .ok_or_else(|| serde::de::Error::custom("an amount like \"1250.50\": digits, a dot, at most two decimals")),
    }
}

#[cfg(test)]
mod tests {
    use super::parse_money;
    use rust_decimal_macros::dec;

    #[test]
    fn amounts_are_read_strictly() {
        assert_eq!(parse_money("1250.50"), Some(dec!(1250.50)));
        assert_eq!(parse_money("7"), Some(dec!(7)));
        assert_eq!(parse_money("0.5"), Some(dec!(0.5)));
        for bad in ["1,250.50", "1250,5", "1.234.5", "12.345", "-5", "+5", "1e3", "1_000", " ", "", ".5", "5.", "0x10", "١٢٣"] {
            assert_eq!(parse_money(bad), None, "{bad}");
        }
    }
}
