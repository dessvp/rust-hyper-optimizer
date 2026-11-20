//! API-key authentication producing a proof token.

use std::sync::Arc;

use axum::extract::{FromRequestParts, Request, State};
use axum::http::HeaderName;
use axum::http::request::Parts;
use axum::middleware::Next;
use axum::response::Response;
use secrecy::{ExposeSecret, SecretString};
use subtle::ConstantTimeEq;

use super::error::ApiError;

/// Header carrying the client's API key.
pub(super) const API_KEY_HEADER: HeaderName = HeaderName::from_static("x-api-key");

/// Shortest accepted key. An empty key would match a request without the header.
const MIN_KEY_BYTES: usize = 16;

/// The configured API key is too short to be a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("API key must be at least {MIN_KEY_BYTES} bytes")]
pub struct WeakApiKey;

/// The expected API key: never logged, wiped on drop, shared without copying the secret.
#[derive(Debug, Clone)]
pub struct ApiKey(Arc<SecretString>);

impl ApiKey {
    /// Accepts a key of at least 16 bytes.
    pub fn new(secret: SecretString) -> Result<Self, WeakApiKey> {
        if secret.expose_secret().len() < MIN_KEY_BYTES {
            return Err(WeakApiKey);
        }
        Ok(Self(Arc::new(secret)))
    }

    /// Constant-time comparison; reveals at most the key length.
    fn matches(&self, presented: &[u8]) -> bool {
        presented.ct_eq(self.0.expose_secret().as_bytes()).into()
    }
}

/// Proof that the request carried a valid API key.
///
/// The field is private, so only this module can mint one: a handler that takes
/// `Authenticated` cannot run for an unauthenticated request, even if a route is mounted
/// without the middleware by mistake.
#[derive(Debug, Clone, Copy)]
pub(super) struct Authenticated(());

/// Rejects requests without a valid key; otherwise attaches the proof token.
pub(super) async fn require_api_key(
    State(expected): State<ApiKey>,
    mut request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let presented = request
        .headers()
        .get(&API_KEY_HEADER)
        .map_or(&[][..], |value| value.as_bytes());
    if !expected.matches(presented) {
        return Err(ApiError::Unauthorized);
    }
    request.extensions_mut().insert(Authenticated(()));
    Ok(next.run(request).await)
}

impl<S: Send + Sync> FromRequestParts<S> for Authenticated {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<Self>()
            .copied()
            .ok_or(ApiError::Unauthorized)
    }
}
