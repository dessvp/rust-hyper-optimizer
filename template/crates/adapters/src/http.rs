//! HTTP edge: the ordered middleware stack, routing, and wire-to-domain conversion.
//!
//! Middleware runs outermost first, so abusive traffic is rejected as cheaply as possible:
//!
//! 1. observability: request id, span, metrics
//! 2. global concurrency limit; excess load is shed with `503`, never queued
//! 3. hard deadline for the whole request
//! 4. payload cap, enforced while the body streams in
//! 5. authentication, producing a proof token the handlers require
//!
//! Every error leaves with the same JSON body, including the ones the framework and the
//! middleware produce without a handler ever running: unknown route, wrong method,
//! oversized body, missed deadline.
//!
//! Below the router, [`serve`] bounds what a connection may do before it has sent a
//! request at all: how many connections, how long to send a request head, how many headers.

mod auth;
mod error;
mod extract;
mod observe;
mod orders;
mod server;

use std::sync::Arc;
use std::time::Duration;

pub use axum::Router;
use axum::error_handling::HandleErrorLayer;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{StatusCode, header};
use axum::routing::get;
use domain::OrderRepo;
use tower::limit::GlobalConcurrencyLimitLayer;
use tower::{BoxError, ServiceBuilder};
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer};
use tower_http::sensitive_headers::SetSensitiveRequestHeadersLayer;
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::TraceLayer;

pub use self::auth::{ApiKey, WeakApiKey};
use self::error::ApiError;
pub use self::server::{ServerLimits, serve};
use crate::telemetry::MetricsHandle;

/// Limits applied to every request before a handler runs. Every field is a hard upper bound.
#[derive(Debug, Clone)]
pub struct HttpConfig {
    /// Requests in flight across the whole server; anything above is shed with `503`.
    pub max_in_flight: usize,
    /// Wall-clock budget for one request, end to end; exceeding it answers `504`.
    pub request_timeout: Duration,
    /// Largest accepted request body, in bytes.
    pub max_body_bytes: usize,
    /// Secret that clients present in the `x-api-key` header.
    pub api_key: ApiKey,
}

/// State shared by all handlers. Cloning is one reference-count bump.
#[derive(Debug)]
pub struct AppState<R> {
    repo: Arc<R>,
}

impl<R> AppState<R> {
    /// Wraps the repository the handlers work against.
    pub fn new(repo: R) -> Self {
        Self {
            repo: Arc::new(repo),
        }
    }
}

impl<R> Clone for AppState<R> {
    fn clone(&self) -> Self {
        Self {
            repo: Arc::clone(&self.repo),
        }
    }
}

/// Builds the public API router with the full middleware stack.
pub fn router<R: OrderRepo>(state: AppState<R>, config: &HttpConfig) -> Router {
    let stack = ServiceBuilder::new()
        // 1. observability
        .layer(SetSensitiveRequestHeadersLayer::new([header::AUTHORIZATION, auth::API_KEY_HEADER]))
        .layer(SetRequestIdLayer::x_request_id(MakeRequestUuid))
        .layer(TraceLayer::new_for_http().make_span_with(observe::make_span))
        .layer(PropagateRequestIdLayer::x_request_id())
        .layer(axum::middleware::from_fn(observe::record_metrics))
        // one error format for everything below, whoever produced it
        .layer(axum::middleware::from_fn(error::uniform_errors))
        // 2. global concurrency limit with load shedding
        .layer(HandleErrorLayer::new(shed_load))
        .load_shed()
        .layer(GlobalConcurrencyLimitLayer::new(config.max_in_flight))
        // 3. hard deadline
        .layer(TimeoutLayer::with_status_code(StatusCode::GATEWAY_TIMEOUT, config.request_timeout))
        // 4. payload cap
        .layer(RequestBodyLimitLayer::new(config.max_body_bytes));

    // 5. authentication guards the business routes only
    let api = orders::routes::<R>().route_layer(axum::middleware::from_fn_with_state(
        config.api_key.clone(),
        auth::require_api_key,
    ));

    Router::new()
        .route("/healthz", get(healthz))
        .merge(api)
        .layer(DefaultBodyLimit::max(config.max_body_bytes))
        .layer(stack)
        .with_state(state)
}

/// Builds the operations router: liveness and Prometheus metrics, without authentication.
///
/// Serve it on a loopback or internal address, never on the public listener.
pub fn ops_router(metrics: MetricsHandle) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/metrics", get(render_metrics))
        .with_state(metrics)
}

async fn healthz() -> StatusCode {
    StatusCode::OK
}

async fn render_metrics(State(metrics): State<MetricsHandle>) -> String {
    metrics.render()
}

async fn shed_load(_: BoxError) -> ApiError {
    ApiError::Overloaded
}

#[cfg(test)]
mod tests {
    use core::convert::Infallible;

    use axum::body::{Body, to_bytes};
    use axum::http::{Method, Request};
    use domain::{ApplyError, CreateOutcome, Cursor, Order, OrderEvent, OrderId, Page, PageLimit};
    use secrecy::SecretString;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::*;
    use crate::mem::MemOrderRepo;

    const KEY: &str = "test-key-0123456789";
    const ID: &str = "018f0e3a-7b1c-7c3e-9d2a-0123456789ab";

    fn config(max_in_flight: usize, request_timeout: Duration) -> HttpConfig {
        HttpConfig {
            max_in_flight,
            request_timeout,
            max_body_bytes: 1024,
            api_key: ApiKey::new(SecretString::from(KEY)).unwrap(),
        }
    }

    fn app(max_in_flight: usize) -> Router {
        router(
            AppState::new(MemOrderRepo::default()),
            &config(max_in_flight, Duration::from_secs(5)),
        )
    }

    /// Sends one request the way a real client does: with `content-type` and `content-length`.
    async fn send(
        app: &Router,
        method: Method,
        uri: &str,
        key: Option<&str>,
        body: &str,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(key) = key {
            request = request.header("x-api-key", key);
        }
        if !body.is_empty() {
            request = request
                .header("content-type", "application/json")
                .header("content-length", body.len());
        }
        let response = app
            .clone()
            .oneshot(request.body(Body::from(body.to_owned())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let json = response
            .headers()
            .get("content-type")
            .is_some_and(|v| v == "application/json");
        let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        assert!(
            json || status.is_success(),
            "{status}: every error must be JSON, got {bytes:?}"
        );
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn post(app: &Router, uri: &str, body: &Value) -> (StatusCode, Value) {
        let body = if body.is_null() {
            String::new()
        } else {
            body.to_string()
        };
        send(app, Method::POST, uri, Some(KEY), &body).await
    }

    async fn get_json(app: &Router, uri: &str) -> (StatusCode, Value) {
        send(app, Method::GET, uri, Some(KEY), "").await
    }

    #[tokio::test]
    async fn order_lifecycle_over_http() {
        let app = app(8);
        let new_order = json!({ "id": ID, "symbol": "btc-usd", "quantity": 10 });

        let (status, body) = post(&app, "/orders", &new_order).await;
        assert_eq!(
            (status, &body["state"], &body["symbol"]),
            (StatusCode::CREATED, &json!("open"), &json!("BTC-USD"))
        );

        // Creating the same id again is idempotent.
        assert_eq!(post(&app, "/orders", &new_order).await.0, StatusCode::OK);

        let (status, body) = post(
            &app,
            &format!("/orders/{ID}/fills"),
            &json!({ "quantity": 4 }),
        )
        .await;
        assert_eq!(
            (status, &body["state"], &body["filled"]),
            (StatusCode::OK, &json!("partially_filled"), &json!(4))
        );

        let (status, body) = post(
            &app,
            &format!("/orders/{ID}/fills"),
            &json!({ "quantity": 7 }),
        )
        .await;
        assert_eq!(
            (status, &body["code"]),
            (StatusCode::CONFLICT, &json!("conflict"))
        );

        assert_eq!(
            post(&app, &format!("/orders/{ID}/cancel"), &Value::Null)
                .await
                .0,
            StatusCode::OK
        );
        assert_eq!(
            post(&app, &format!("/orders/{ID}/cancel"), &Value::Null)
                .await
                .0,
            StatusCode::CONFLICT
        );

        let (status, body) = get_json(&app, &format!("/orders/{ID}")).await;
        assert_eq!(
            (status, &body["state"]),
            (StatusCode::OK, &json!("cancelled"))
        );
    }

    #[tokio::test]
    async fn hostile_input_is_rejected_at_the_boundary() {
        let app = app(8);
        let rejected = [
            json!({ "id": ID, "symbol": "btc-usd", "quantity": 0 }),
            json!({ "id": ID, "symbol": "", "quantity": 1 }),
            json!({ "id": ID, "symbol": "btc-usd", "quantity": 1, "admin": true }),
            json!({ "id": "not-a-uuid", "symbol": "btc-usd", "quantity": 1 }),
            // serde alone would accept a positional array for the struct.
            json!([ID, "btc-usd", 1]),
            json!("btc-usd"),
        ];
        for body in rejected {
            let (status, answer) = post(&app, "/orders", &body).await;
            assert!(status.is_client_error(), "{body} -> {status}");
            assert_eq!(answer["code"], json!("invalid_request"), "{body}");
        }
        let (_, listed) = get_json(&app, "/orders").await;
        assert_eq!(
            listed["items"],
            json!([]),
            "a rejected request must not create anything"
        );

        let (status, _) = send(&app, Method::POST, "/orders", Some(KEY), "{ not json").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, body) = get_json(&app, "/orders/not-a-uuid").await;
        assert_eq!(
            (status, &body["code"]),
            (StatusCode::BAD_REQUEST, &json!("invalid_request"))
        );
    }

    #[tokio::test]
    async fn every_error_has_the_same_json_shape() {
        let app = app(8);

        let (status, body) = get_json(&app, "/no/such/route").await;
        assert_eq!(
            (status, &body["code"]),
            (StatusCode::NOT_FOUND, &json!("not_found"))
        );

        let (status, body) = send(&app, Method::DELETE, "/orders", Some(KEY), "").await;
        assert_eq!(
            (status, &body["code"]),
            (StatusCode::METHOD_NOT_ALLOWED, &json!("method_not_allowed"))
        );

        // Declared too large: refused from the content-length header alone.
        let oversized = json!({ "id": ID, "symbol": "x".repeat(4096), "quantity": 1 });
        let (status, body) = post(&app, "/orders", &oversized).await;
        assert_eq!(
            (status, &body["code"]),
            (StatusCode::PAYLOAD_TOO_LARGE, &json!("payload_too_large"))
        );

        let unknown = "018f0e3a-7b1c-7c3e-9d2a-ffffffffffff";
        let (status, body) = get_json(&app, &format!("/orders/{unknown}")).await;
        assert_eq!(
            (status, &body["code"]),
            (StatusCode::NOT_FOUND, &json!("not_found"))
        );
        assert!(body["message"].is_string());

        let request = Request::builder()
            .method(Method::POST)
            .uri("/orders")
            .header("x-api-key", KEY)
            .header("content-type", "text/plain")
            .body(Body::from("id=1"))
            .unwrap();
        assert_eq!(
            app.clone().oneshot(request).await.unwrap().status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );
    }

    #[tokio::test]
    async fn business_routes_require_the_api_key() {
        let app = app(8);
        for key in [None, Some("wrong-key-0123456789"), Some("")] {
            let (status, body) = send(&app, Method::GET, "/orders", key, "").await;
            assert_eq!(
                (status, &body["code"]),
                (StatusCode::UNAUTHORIZED, &json!("unauthorized"))
            );
        }
        assert_eq!(
            send(&app, Method::GET, "/healthz", None, "").await.0,
            StatusCode::OK
        );
        assert!(ApiKey::new(SecretString::from("short")).is_err());
    }

    #[tokio::test]
    async fn listing_is_paginated_by_cursor() {
        let app = app(8);
        for n in 1..=3 {
            let id = format!("018f0e3a-7b1c-7c3e-9d2a-00000000000{n}");
            let (status, _) = post(
                &app,
                "/orders",
                &json!({ "id": id, "symbol": "eth", "quantity": n }),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED);
        }
        let (_, first) = get_json(&app, "/orders?limit=2").await;
        assert_eq!(first["items"].as_array().map(Vec::len), Some(2));
        let next = first["next"].as_i64().unwrap();
        let (_, second) = get_json(&app, &format!("/orders?limit=2&after={next}")).await;
        assert_eq!(second["items"].as_array().map(Vec::len), Some(1));
        assert_eq!(second["next"], Value::Null);

        assert_eq!(
            get_json(&app, "/orders?limit=1000").await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            get_json(&app, "/orders?limit=two").await.0,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn excess_load_is_shed_not_queued() {
        let (status, body) = send(&app(0), Method::GET, "/healthz", None, "").await;
        assert_eq!(
            (status, &body["code"]),
            (StatusCode::SERVICE_UNAVAILABLE, &json!("overloaded"))
        );
    }

    /// A repository whose reads never finish in time.
    #[derive(Default)]
    struct SlowRepo(MemOrderRepo);

    impl OrderRepo for SlowRepo {
        type Error = Infallible;

        async fn create(&self, order: &Order) -> Result<CreateOutcome, Self::Error> {
            self.0.create(order).await
        }

        async fn get(&self, id: OrderId) -> Result<Option<Order>, Self::Error> {
            tokio::time::sleep(Duration::from_secs(30)).await;
            self.0.get(id).await
        }

        async fn apply(
            &self,
            id: OrderId,
            event: OrderEvent,
        ) -> Result<Order, ApplyError<Self::Error>> {
            self.0.apply(id, event).await
        }

        async fn list(&self, after: Option<Cursor>, limit: PageLimit) -> Result<Page, Self::Error> {
            self.0.list(after, limit).await
        }
    }

    #[tokio::test]
    async fn a_request_past_its_deadline_is_abandoned() {
        let app = router(
            AppState::new(SlowRepo::default()),
            &config(8, Duration::from_millis(50)),
        );
        let (status, body) = get_json(&app, &format!("/orders/{ID}")).await;
        assert_eq!(
            (status, &body["code"]),
            (StatusCode::GATEWAY_TIMEOUT, &json!("timeout"))
        );
    }

    #[tokio::test]
    async fn metrics_live_on_the_operations_router_only() {
        let (status, body) = get_json(&app(8), "/metrics").await;
        assert_eq!(
            (status, &body["code"]),
            (StatusCode::NOT_FOUND, &json!("not_found"))
        );

        let ops = ops_router(MetricsHandle::detached().unwrap());
        for uri in ["/healthz", "/metrics"] {
            let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
            assert_eq!(
                ops.clone().oneshot(request).await.unwrap().status(),
                StatusCode::OK,
                "{uri}"
            );
        }
    }
}
