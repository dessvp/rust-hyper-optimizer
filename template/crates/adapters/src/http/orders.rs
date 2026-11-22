//! Order routes: wire types, their conversion into domain types, and handlers.
//!
//! kit:example

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use domain::{
    ApplyError, CreateOutcome, Cursor, Order, OrderEvent, OrderId, OrderRepo, PageLimit, Quantity,
    Symbol,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::AppState;
use super::auth::Authenticated;
use super::error::ApiError;
use super::extract::{ApiJson, ApiPath, ApiQuery};

const DEFAULT_PAGE: u32 = 50;

pub(super) fn routes<R: OrderRepo>() -> Router<AppState<R>> {
    Router::new()
        .route("/orders", post(create::<R>).get(list::<R>))
        .route("/orders/{id}", get(fetch::<R>))
        .route("/orders/{id}/fills", post(fill::<R>))
        .route("/orders/{id}/cancel", post(cancel::<R>))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateOrder {
    id: Uuid,
    symbol: String,
    quantity: u64,
}

impl TryFrom<CreateOrder> for Order {
    type Error = ApiError;

    fn try_from(body: CreateOrder) -> Result<Self, Self::Error> {
        let symbol = Symbol::try_new(body.symbol).map_err(|e| ApiError::invalid("symbol", &e))?;
        let quantity = parse_quantity(body.quantity)?;
        Ok(Self::new(OrderId::new(body.id), symbol, quantity))
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FillOrder {
    quantity: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListParams {
    after: Option<i64>,
    limit: Option<u32>,
}

/// Borrowed view of an order: serialised straight from the domain value, no copies.
#[derive(Debug, Serialize)]
struct OrderView<'a> {
    id: Uuid,
    symbol: &'a str,
    quantity: u64,
    filled: u64,
    state: &'static str,
}

impl<'a> From<&'a Order> for OrderView<'a> {
    fn from(order: &'a Order) -> Self {
        Self {
            id: order.id().get(),
            symbol: order.symbol().as_ref(),
            quantity: order.quantity().into_inner(),
            filled: order.filled(),
            state: order.state().name(),
        }
    }
}

#[derive(Debug, Serialize)]
struct PageView<'a> {
    items: Vec<OrderView<'a>>,
    next: Option<i64>,
}

fn parse_quantity(raw: u64) -> Result<Quantity, ApiError> {
    Quantity::try_new(raw).map_err(|e| ApiError::invalid("quantity", &e))
}

fn respond(status: StatusCode, order: &Order) -> Response {
    (status, Json(OrderView::from(order))).into_response()
}

async fn create<R: OrderRepo>(
    _: Authenticated,
    State(state): State<AppState<R>>,
    ApiJson(body): ApiJson<CreateOrder>,
) -> Result<Response, ApiError> {
    let order = Order::try_from(body)?;
    match state
        .repo
        .create(&order)
        .await
        .map_err(|e| ApiError::internal(&e))?
    {
        CreateOutcome::Created => Ok(respond(StatusCode::CREATED, &order)),
        CreateOutcome::AlreadyExists(existing) => Ok(respond(StatusCode::OK, &existing)),
    }
}

async fn fetch<R: OrderRepo>(
    _: Authenticated,
    State(state): State<AppState<R>>,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<Response, ApiError> {
    match state
        .repo
        .get(OrderId::new(id))
        .await
        .map_err(|e| ApiError::internal(&e))?
    {
        Some(order) => Ok(respond(StatusCode::OK, &order)),
        None => Err(ApiError::NotFound("order")),
    }
}

async fn fill<R: OrderRepo>(
    _: Authenticated,
    State(state): State<AppState<R>>,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(body): ApiJson<FillOrder>,
) -> Result<Response, ApiError> {
    apply(&state, id, OrderEvent::Fill(parse_quantity(body.quantity)?)).await
}

async fn cancel<R: OrderRepo>(
    _: Authenticated,
    State(state): State<AppState<R>>,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<Response, ApiError> {
    apply(&state, id, OrderEvent::Cancel).await
}

async fn apply<R: OrderRepo>(
    state: &AppState<R>,
    id: Uuid,
    event: OrderEvent,
) -> Result<Response, ApiError> {
    match state.repo.apply(OrderId::new(id), event).await {
        Ok(order) => Ok(respond(StatusCode::OK, &order)),
        Err(ApplyError::NotFound) => Err(ApiError::NotFound("order")),
        Err(ApplyError::Rejected(reason)) => Err(ApiError::Conflict(reason.to_string())),
        Err(ApplyError::Storage(error)) => Err(ApiError::internal(&error)),
    }
}

async fn list<R: OrderRepo>(
    _: Authenticated,
    State(state): State<AppState<R>>,
    ApiQuery(params): ApiQuery<ListParams>,
) -> Result<Response, ApiError> {
    let limit = PageLimit::try_new(params.limit.unwrap_or(DEFAULT_PAGE))
        .map_err(|e| ApiError::invalid("limit", &e))?;
    let page = state
        .repo
        .list(params.after.map(Cursor::new), limit)
        .await
        .map_err(|e| ApiError::internal(&e))?;
    let view = PageView {
        items: page.items.iter().map(OrderView::from).collect(),
        next: page.next.map(Cursor::get),
    };
    Ok(Json(view).into_response())
}
