//! The HTTP slice of any `lifecycle!` machine, written once: firing an event, asking what an
//! entity may do now, and the machine itself, for every entity whose lifecycle is a table.
//!
//! An entity gets it by implementing [`Lifecycle`] (its current state, by id) and, when its
//! events carry no data, [`Transitions`] (fire one): the `lifecycle` crate's ports, which the
//! gRPC brick serves too. Then it mounts the routes:
//!
//! - `GET  {base}/lifecycle` — the machine: its initial state, states, events and table;
//! - `GET  {base}/{id}/events` — the entity's state, whether it is terminal, what it accepts;
//! - `POST {base}/{id}/events/{event}` — fire an event by its wire name (only with
//!   [`Transitions`]).
//!
//! Names on the wire are the ones `lifecycle!` writes (`partially_filled`), so they never
//! drift from the table. An event the machine does not have is `404`; one the state does
//! not accept is `409`, and says what it would accept. Events whose data decides the next
//! state (a fill's quantity) keep their own handler and still get the read routes.
//!
//! This is a brick: not scaffolded, added when an entity needs it, by
//! `scripts/add-brick.sh http-lifecycle <repo>` in the kit (it lands here, in
//! `crates/adapters/src/http/`, with its re-exports and its dependency). Then, in the
//! entity's routes:
//!
//! ```ignore
//! // Events without data: the store fires them, and every route comes with it.
//! .merge(transition_routes::<PaymentStore, AppState<R>>("/payments", Arc::clone(&payments)))
//!
//! // Events with data (an order's fill): its own handlers fire them; the read routes
//! // still come from the table.
//! struct OrderLifecycle<R>(Arc<R>);
//! impl<R: OrderRepo> Lifecycle for OrderLifecycle<R> {
//!     type Machine = OrderState;
//!     type Id = Uuid;
//!     type Error = R::Error;
//!     const ENTITY: &'static str = "order";
//!     async fn state(&self, id: Uuid) -> Result<Option<OrderState>, R::Error> {
//!         Ok(self.0.get(OrderId::new(id)).await?.map(|order| order.state()))
//!     }
//! }
//! .merge(lifecycle_routes::<OrderLifecycle<R>, AppState<R>>("/orders", lifecycle))
//! ```
//!
//! Merge them before the router's authentication layer: every handler takes the
//! `Authenticated` proof. The tests below hold the routes to the table for every state and
//! event pair; an entity's own store needs only its own storage test.

use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use lifecycle::{Event, Fired, Lifecycle, Machine, Transitions};
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::auth::Authenticated;
use super::error::ApiError;
use super::extract::ApiPath;

/// The read routes, under `base` (`/orders`), on their own state: merge them into the API
/// router before its authentication layer.
pub fn lifecycle_routes<L, S>(base: &str, store: Arc<L>) -> Router<S>
where
    L: Lifecycle<Id: DeserializeOwned>,
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route(&format!("{base}/lifecycle"), get(describe::<L>))
        .route(&format!("{base}/{{id}}/events"), get(allowed::<L>))
        .with_state(store)
}

/// The read routes and the route that fires an event, under `base`.
pub fn transition_routes<T, S>(base: &str, store: Arc<T>) -> Router<S>
where
    T: Transitions<Id: DeserializeOwned, View: Serialize>,
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route(&format!("{base}/lifecycle"), get(describe::<T>))
        .route(&format!("{base}/{{id}}/events"), get(allowed::<T>))
        .route(&format!("{base}/{{id}}/events/{{event}}"), post(fire::<T>))
        .with_state(store)
}

#[derive(Serialize)]
struct StateView {
    name: &'static str,
    terminal: bool,
}

#[derive(Serialize)]
struct Move {
    from: &'static str,
    event: &'static str,
    to: &'static str,
}

#[derive(Serialize)]
struct MachineView {
    entity: &'static str,
    initial: &'static str,
    states: Vec<StateView>,
    events: Vec<&'static str>,
    transitions: Vec<Move>,
}

#[derive(Serialize)]
struct AllowedView {
    state: &'static str,
    terminal: bool,
    allowed: Vec<&'static str>,
}

fn allowed_names<M: Machine>(state: M) -> Vec<&'static str> {
    state.allowed().map(Event::name).collect()
}

async fn describe<L: Lifecycle>(_: Authenticated) -> Json<MachineView> {
    let states = <L::Machine as Machine>::all();
    let events = <<L::Machine as Machine>::Event as Event>::all();
    Json(MachineView {
        entity: L::ENTITY,
        initial: <L::Machine as Machine>::INITIAL.name(),
        states: states
            .iter()
            .map(|state| StateView {
                name: state.name(),
                terminal: state.is_terminal(),
            })
            .collect(),
        events: events.iter().map(|event| event.name()).collect(),
        transitions: states
            .iter()
            .flat_map(|from| {
                events.iter().filter_map(move |event| {
                    from.next(*event).map(|to| Move {
                        from: from.name(),
                        event: event.name(),
                        to: to.name(),
                    })
                })
            })
            .collect(),
    })
}

async fn allowed<L: Lifecycle<Id: DeserializeOwned>>(
    _: Authenticated,
    State(store): State<Arc<L>>,
    ApiPath(id): ApiPath<L::Id>,
) -> Result<Json<AllowedView>, ApiError> {
    match store.state(id).await.map_err(|e| ApiError::internal(&e))? {
        Some(state) => Ok(Json(AllowedView {
            state: state.name(),
            terminal: state.is_terminal(),
            allowed: allowed_names(state),
        })),
        None => Err(ApiError::NotFound(L::ENTITY)),
    }
}

async fn fire<T: Transitions<Id: DeserializeOwned, View: Serialize>>(
    _: Authenticated,
    State(store): State<Arc<T>>,
    ApiPath((id, name)): ApiPath<(T::Id, String)>,
) -> Result<Response, ApiError> {
    let Some(event) = <<T::Machine as Machine>::Event as Event>::from_name(&name) else {
        let known: Vec<&str> = <<T::Machine as Machine>::Event as Event>::all()
            .iter()
            .map(|event| event.name())
            .collect();
        return Err(ApiError::rejected(
            StatusCode::NOT_FOUND,
            format!(
                "{} has no event `{name}`: its events are {}",
                T::ENTITY,
                known.join(", ")
            ),
        ));
    };
    match store
        .fire(id, event)
        .await
        .map_err(|e| ApiError::internal(&e))?
    {
        Fired::Moved { view, .. } => Ok(Json(view).into_response()),
        Fired::NotFound => Err(ApiError::NotFound(T::ENTITY)),
        Fired::Refused(state) => {
            let allowed = allowed_names(state);
            let accepts = if allowed.is_empty() {
                "nothing more: it is terminal".to_owned()
            } else {
                allowed.join(", ")
            };
            Err(ApiError::Conflict(format!(
                "{} is {} and does not accept `{}`; it accepts {accepts}",
                T::ENTITY,
                state.name(),
                event.name()
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    //! The routes against the table, for every state and every event: whatever machine an
    //! entity has, its HTTP answers are the table's.

    use std::collections::HashMap;
    use std::sync::Arc;

    use axum::Router;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use lifecycle::{Event, Machine};
    use parking_lot::Mutex;
    use serde::Serialize;
    use serde_json::Value;
    use tower::ServiceExt;
    use uuid::Uuid;

    use secrecy::SecretString;

    use lifecycle::{Fired, Lifecycle, Transitions};

    use super::{lifecycle_routes, transition_routes};
    use crate::http::ApiKey;
    use crate::http::auth::require_api_key;

    const KEY: &str = "test-key-0123456789abcdef0123456789";

    lifecycle::lifecycle! {
        /// A payment, for the tests: a second machine beside the order's.
        pub enum Payment {
            /// Waiting for the customer.
            Open,
            /// Being settled.
            Settling,
            /// Done.
            Paid,
            /// Given up.
            Canceled,
        }
        /// What can happen to a payment.
        pub enum PaymentEvent {
            /// The customer confirms.
            Confirm,
            /// The processor reports success.
            Succeed,
            /// Either side cancels.
            Cancel,
        }
        initial Open;
        transitions {
            Open + Confirm => Settling,
            Open + Cancel => Canceled,
            Settling + Succeed => Paid,
        }
        terminal [Paid, Canceled];
        tests payment_table_tests;
    }

    /// Entities in memory, each a state of machine `M`.
    struct Store<M> {
        states: Mutex<HashMap<Uuid, M>>,
    }

    #[derive(Debug, thiserror::Error)]
    #[error("never fails")]
    struct Never;

    #[derive(Serialize)]
    struct View {
        state: &'static str,
    }

    impl<M: Machine> Lifecycle for Store<M> {
        type Machine = M;
        type Id = Uuid;
        type Error = Never;
        const ENTITY: &'static str = "payment";

        async fn state(&self, id: Uuid) -> Result<Option<M>, Never> {
            Ok(self.states.lock().get(&id).copied())
        }
    }

    impl<M: Machine> Transitions for Store<M> {
        type View = View;

        async fn fire(&self, id: Uuid, event: M::Event) -> Result<Fired<View, M>, Never> {
            let mut states = self.states.lock();
            let Some(state) = states.get_mut(&id) else {
                return Ok(Fired::NotFound);
            };
            match state.next(event) {
                Some(next) => {
                    *state = next;
                    Ok(Fired::Moved {
                        state: next,
                        view: View { state: next.name() },
                    })
                }
                None => Ok(Fired::Refused(*state)),
            }
        }
    }

    /// The routes behind the API's own authentication, as the router mounts them.
    fn authenticated(routes: Router) -> Router {
        routes.route_layer(axum::middleware::from_fn_with_state(
            ApiKey::new(SecretString::from(KEY)).unwrap(),
            require_api_key,
        ))
    }

    fn app<M: Machine>(store: Arc<Store<M>>) -> Router {
        authenticated(transition_routes::<Store<M>, ()>("/payments", store))
    }

    async fn call(app: &Router, method: &str, uri: &str) -> (StatusCode, Value) {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .header("x-api-key", KEY)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 16)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    /// Every state and event, over HTTP: `200` and the table's next state where the table
    /// has one, `409` and the state unchanged where it has none.
    async fn routes_follow_the_table<M: Machine>() {
        for state in M::all() {
            for event in <M::Event as Event>::all() {
                let id = Uuid::now_v7();
                let store = Arc::new(Store {
                    states: Mutex::new(HashMap::from([(id, *state)])),
                });
                let app = app(Arc::clone(&store));
                let (status, body) = call(
                    &app,
                    "POST",
                    &format!("/payments/{id}/events/{}", event.name()),
                )
                .await;
                if let Some(next) = state.next(*event) {
                    assert_eq!(status, StatusCode::OK, "{state:?} + {event:?}");
                    assert_eq!(body["state"], next.name(), "{state:?} + {event:?}");
                } else {
                    assert_eq!(status, StatusCode::CONFLICT, "{state:?} + {event:?}");
                    assert_eq!(store.states.lock().get(&id).copied(), Some(*state));
                }
                let (status, body) = call(&app, "GET", &format!("/payments/{id}/events")).await;
                assert_eq!(status, StatusCode::OK);
                let now = state.next(*event).unwrap_or(*state);
                assert_eq!(body["state"], now.name());
                assert_eq!(body["terminal"], now.is_terminal());
                let allowed: Vec<&str> = now.allowed().map(Event::name).collect();
                assert_eq!(body["allowed"], serde_json::json!(allowed));
            }
        }
    }

    #[tokio::test]
    async fn a_payment_machine_is_served_as_its_table() {
        routes_follow_the_table::<Payment>().await;
    }

    #[tokio::test]
    async fn the_machine_describes_itself_with_its_wire_names() {
        let app = app::<Payment>(Arc::new(Store {
            states: Mutex::new(HashMap::new()),
        }));
        let (status, body) = call(&app, "GET", "/payments/lifecycle").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["initial"], "open");
        assert_eq!(
            body["events"],
            serde_json::json!(["confirm", "succeed", "cancel"])
        );
        assert_eq!(body["transitions"].as_array().map(Vec::len), Some(3));
        assert_eq!(
            body["states"][2],
            serde_json::json!({"name": "paid", "terminal": true})
        );
    }

    #[tokio::test]
    async fn unknown_ids_and_events_are_named_in_the_answer() {
        let id = Uuid::now_v7();
        let app = app::<Payment>(Arc::new(Store {
            states: Mutex::new(HashMap::from([(id, Payment::Paid)])),
        }));
        let (status, body) = call(&app, "POST", &format!("/payments/{id}/events/refund")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            body["message"],
            "payment has no event `refund`: its events are confirm, succeed, cancel"
        );
        let (status, body) = call(&app, "POST", &format!("/payments/{id}/events/cancel")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            body["message"],
            "payment is paid and does not accept `cancel`; it accepts nothing more: it is terminal"
        );
        let other = Uuid::now_v7();
        let (status, body) = call(&app, "GET", &format!("/payments/{other}/events")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["message"], "payment not found");
    }

    #[tokio::test]
    async fn the_read_routes_alone_fire_nothing() {
        let id = Uuid::now_v7();
        let store = Arc::new(Store {
            states: Mutex::new(HashMap::from([(id, Payment::Open)])),
        });
        let app = authenticated(lifecycle_routes::<Store<Payment>, ()>(
            "/payments",
            Arc::clone(&store),
        ));
        let (status, _) = call(&app, "POST", &format!("/payments/{id}/events/confirm")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(store.states.lock().get(&id).copied(), Some(Payment::Open));
        let (status, body) = call(&app, "GET", &format!("/payments/{id}/events")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["allowed"], serde_json::json!(["confirm", "cancel"]));
    }
}
