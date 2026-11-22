//! The one error type handlers return, its wire form, and the layer that gives every
//! other error response the same form.

use core::error::Error;

use axum::Json;
use axum::extract::Request;
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde::Serialize;

use crate::telemetry::ErrorChain;

/// Everything a request can fail with. Messages are safe to show to clients.
#[derive(Debug, thiserror::Error)]
pub(super) enum ApiError {
    #[error("invalid {field}: {reason}")]
    Invalid { field: &'static str, reason: String },
    #[error("{detail}")]
    Rejected { status: StatusCode, detail: String },
    #[error("missing or invalid API key")]
    Unauthorized,
    /// The named thing does not exist (`order not found`).
    #[error("{0} not found")]
    NotFound(&'static str),
    #[error("{0}")]
    Conflict(String),
    #[error("server is overloaded, retry later")]
    Overloaded,
    #[error("internal error")]
    Internal,
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    code: &'static str,
    message: &'a str,
}

impl ApiError {
    /// A field failed domain validation.
    pub(super) fn invalid(field: &'static str, reason: &dyn Error) -> Self {
        Self::Invalid {
            field,
            reason: reason.to_string(),
        }
    }

    /// The request could not be read as what the route expects.
    pub(super) fn rejected(status: StatusCode, detail: impl Into<String>) -> Self {
        Self::Rejected {
            status,
            detail: detail.into(),
        }
    }

    /// Logs the real cause, with every underlying cause, and hides it from the client.
    #[cold]
    pub(super) fn internal(error: &(dyn Error + 'static)) -> Self {
        tracing::error!(error = %ErrorChain(error), "request failed");
        Self::Internal
    }

    /// The standard body for an error response that arrived without one.
    fn from_status(status: StatusCode) -> Self {
        let detail = match status {
            StatusCode::NOT_FOUND => "no such route",
            StatusCode::METHOD_NOT_ALLOWED => "method not allowed on this route",
            StatusCode::PAYLOAD_TOO_LARGE => "request body is too large",
            StatusCode::GATEWAY_TIMEOUT => "the request took too long and was abandoned",
            other => other.canonical_reason().unwrap_or("request failed"),
        };
        Self::rejected(status, detail)
    }

    const fn status(&self) -> StatusCode {
        match self {
            Self::Invalid { .. } => StatusCode::BAD_REQUEST,
            Self::Rejected { status, .. } => *status,
            Self::Unauthorized => StatusCode::UNAUTHORIZED,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::Overloaded => StatusCode::SERVICE_UNAVAILABLE,
            Self::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

/// Stable machine-readable code for a status. Clients branch on this, not on the message.
const fn code(status: StatusCode) -> &'static str {
    match status.as_u16() {
        401 => "unauthorized",
        404 => "not_found",
        405 => "method_not_allowed",
        409 => "conflict",
        413 => "payload_too_large",
        429 => "rate_limited",
        503 => "overloaded",
        504 => "timeout",
        400..=499 => "invalid_request",
        _ => "internal",
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.status();
        let message = self.to_string();
        (
            status,
            Json(ErrorBody {
                code: code(status),
                message: &message,
            }),
        )
            .into_response()
    }
}

/// Rewrites any error response that is not already in the JSON error format.
///
/// Routing misses, wrong methods, the body cap and the deadline all answer before a
/// handler runs, each with its own empty or plain-text body. Clients should not have to
/// care who rejected them.
pub(super) async fn uniform_errors(request: Request, next: Next) -> Response {
    let response = next.run(request).await;
    let status = response.status();
    let is_error = status.is_client_error() || status.is_server_error();
    let is_json = response
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|value| value.as_bytes().starts_with(b"application/json"));
    if !is_error || is_json {
        return response;
    }
    let mut uniform = ApiError::from_status(status).into_response();
    for name in [header::ALLOW, header::RETRY_AFTER] {
        if let Some(value) = response.headers().get(&name) {
            uniform.headers_mut().insert(name, value.clone());
        }
    }
    uniform
}
