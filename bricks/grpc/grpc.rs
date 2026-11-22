//! gRPC face: the lifecycle service of `proto/lifecycle/v1/lifecycle.proto` for any entity
//! whose state is a `lifecycle!` table, and the server that runs it within hard bounds.
//!
//! It serves the same ports as the HTTP lifecycle routes ([`lifecycle::Lifecycle`] and
//! [`lifecycle::Transitions`]), so an entity's store, written once, answers both faces. The
//! answers follow the table: an unknown entity or event name is `NOT_FOUND`, an event the
//! state does not accept is `FAILED_PRECONDITION` (nothing changed), and a storage failure
//! is `INTERNAL`, logged and never shown.
//!
//! This is a brick: not scaffolded, added by `scripts/add-brick.sh grpc <repo>` in the kit.
//! Then, in `app`, serve it on its own listener beside the HTTP one:
//!
//! ```ignore
//! let listener = tokio::net::TcpListener::bind(config.grpc_addr).await?;
//! tasks.spawn(adapters::grpc::serve(
//!     listener,
//!     LifecycleService::new(Arc::clone(&payments)),
//!     &GrpcLimits::default(),
//!     shutdown.clone().cancelled_owned(),
//! ));
//! ```
//!
//! A second entity gets its own `LifecycleService` behind its own route prefix, or its own
//! `.proto`; the bounds stay the same.

use core::future::Future;
use core::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use lifecycle::{Event, Fired, Machine, Transitions};
use proto::lifecycle::v1::lifecycle_server::{Lifecycle as LifecycleRpc, LifecycleServer};
use proto::lifecycle::v1::{
    DescribeRequest, EntityRequest, EntityState, FireRequest, Machine as MachineMessage, Move,
    State,
};
use tonic::transport::Server;
use tonic::transport::server::TcpIncoming;
use tonic::{Request, Response, Status};

use crate::telemetry::ErrorChain;

/// Hard bounds on what one client may make the server do. Every field is an upper bound.
#[derive(Debug, Clone)]
pub struct GrpcLimits {
    /// Wall-clock budget for one call; exceeding it answers `DEADLINE_EXCEEDED`.
    pub request_timeout: Duration,
    /// Calls in flight on one connection; more wait for a free slot.
    pub per_connection: usize,
    /// Largest accepted message, in bytes; larger is `RESOURCE_EXHAUSTED`.
    pub max_message_bytes: usize,
    /// How often an idle connection is probed, and how long a probe may go unanswered.
    pub keepalive: Duration,
}

impl Default for GrpcLimits {
    fn default() -> Self {
        Self {
            request_timeout: Duration::from_secs(10),
            per_connection: 64,
            max_message_bytes: 64 * 1024,
            keepalive: Duration::from_secs(30),
        }
    }
}

/// The lifecycle service over an entity's store.
#[derive(Debug)]
pub struct LifecycleService<T> {
    store: Arc<T>,
}

impl<T> LifecycleService<T> {
    /// Serves `store`, shared with whatever else uses it (the HTTP routes).
    pub const fn new(store: Arc<T>) -> Self {
        Self { store }
    }
}

/// Serves `service` on `listener` until `shutdown` resolves, then finishes the calls in
/// flight and returns.
pub async fn serve<T>(
    listener: tokio::net::TcpListener,
    service: LifecycleService<T>,
    limits: &GrpcLimits,
    shutdown: impl Future<Output = ()> + Send,
) -> Result<(), tonic::transport::Error>
where
    T: Transitions<Id: FromStr>,
{
    let service = LifecycleServer::new(service).max_decoding_message_size(limits.max_message_bytes);
    Server::builder()
        .timeout(limits.request_timeout)
        .concurrency_limit_per_connection(limits.per_connection)
        .http2_keepalive_interval(Some(limits.keepalive))
        .http2_keepalive_timeout(Some(limits.keepalive))
        .add_service(service)
        .serve_with_incoming_shutdown(TcpIncoming::from(listener), shutdown)
        .await
}

fn entity_state<M: Machine>(state: M) -> EntityState {
    EntityState {
        state: state.name().to_owned(),
        terminal: state.is_terminal(),
        allowed: state
            .allowed()
            .map(|event| event.name().to_owned())
            .collect(),
    }
}

/// Logs the real cause, with every underlying cause, and hides it from the client.
#[cold]
fn internal(error: &(dyn core::error::Error + 'static)) -> Status {
    tracing::error!(error = %ErrorChain(error), "grpc call failed");
    Status::internal("internal error")
}

fn parse_id<T: Transitions<Id: FromStr>>(raw: &str) -> Result<T::Id, Status> {
    raw.parse()
        .map_err(|_| Status::invalid_argument(format!("invalid {} id", T::ENTITY)))
}

#[tonic::async_trait]
impl<T> LifecycleRpc for LifecycleService<T>
where
    T: Transitions<Id: FromStr>,
{
    async fn describe(
        &self,
        _: Request<DescribeRequest>,
    ) -> Result<Response<MachineMessage>, Status> {
        let states = <T::Machine as Machine>::all();
        let events = <<T::Machine as Machine>::Event as Event>::all();
        Ok(Response::new(MachineMessage {
            entity: T::ENTITY.to_owned(),
            initial: <T::Machine as Machine>::INITIAL.name().to_owned(),
            states: states
                .iter()
                .map(|state| State {
                    name: state.name().to_owned(),
                    terminal: state.is_terminal(),
                })
                .collect(),
            events: events.iter().map(|event| event.name().to_owned()).collect(),
            transitions: states
                .iter()
                .flat_map(|from| {
                    events.iter().filter_map(move |event| {
                        from.next(*event).map(|to| Move {
                            from: from.name().to_owned(),
                            event: event.name().to_owned(),
                            to: to.name().to_owned(),
                        })
                    })
                })
                .collect(),
        }))
    }

    async fn allowed(
        &self,
        request: Request<EntityRequest>,
    ) -> Result<Response<EntityState>, Status> {
        let id = parse_id::<T>(&request.get_ref().id)?;
        match self.store.state(id).await.map_err(|e| internal(&e))? {
            Some(state) => Ok(Response::new(entity_state(state))),
            None => Err(Status::not_found(format!("{} not found", T::ENTITY))),
        }
    }

    async fn fire(&self, request: Request<FireRequest>) -> Result<Response<EntityState>, Status> {
        let FireRequest { id, event } = request.into_inner();
        let id = parse_id::<T>(&id)?;
        let Some(fired) = <<T::Machine as Machine>::Event as Event>::from_name(&event) else {
            let known: Vec<&str> = <<T::Machine as Machine>::Event as Event>::all()
                .iter()
                .map(|event| event.name())
                .collect();
            return Err(Status::not_found(format!(
                "{} has no event `{event}`: its events are {}",
                T::ENTITY,
                known.join(", ")
            )));
        };
        match self.store.fire(id, fired).await.map_err(|e| internal(&e))? {
            Fired::Moved { state, .. } => Ok(Response::new(entity_state(state))),
            Fired::NotFound => Err(Status::not_found(format!("{} not found", T::ENTITY))),
            Fired::Refused(state) => Err(Status::failed_precondition(format!(
                "{} is {} and does not accept `{event}`",
                T::ENTITY,
                state.name()
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    //! The service against the table over a real socket, for every state and every event.

    use std::collections::HashMap;
    use std::sync::Arc;

    use lifecycle::{Event, Fired, Lifecycle, Transitions};
    use parking_lot::Mutex;
    use proto::lifecycle::v1::lifecycle_client::LifecycleClient;
    use proto::lifecycle::v1::{DescribeRequest, EntityRequest, FireRequest};
    use tokio::task::JoinSet;
    use tokio_util::sync::CancellationToken;
    use tonic::Code;
    use tonic::transport::Channel;
    use uuid::Uuid;

    use super::{GrpcLimits, LifecycleService, serve};

    lifecycle::lifecycle! {
        /// A payment, for the tests.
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

    #[derive(Debug, thiserror::Error)]
    #[error("never fails")]
    struct Never;

    struct Store {
        states: Mutex<HashMap<Uuid, Payment>>,
    }

    impl Lifecycle for Store {
        type Machine = Payment;
        type Id = Uuid;
        type Error = Never;
        const ENTITY: &'static str = "payment";

        async fn state(&self, id: Uuid) -> Result<Option<Payment>, Never> {
            Ok(self.states.lock().get(&id).copied())
        }
    }

    impl Transitions for Store {
        type View = ();

        async fn fire(&self, id: Uuid, event: PaymentEvent) -> Result<Fired<(), Payment>, Never> {
            let mut states = self.states.lock();
            let Some(state) = states.get_mut(&id) else {
                return Ok(Fired::NotFound);
            };
            match state.next(event) {
                Some(next) => {
                    *state = next;
                    Ok(Fired::Moved {
                        state: next,
                        view: (),
                    })
                }
                None => Ok(Fired::Refused(*state)),
            }
        }
    }

    /// The server on a free port of its own, and a client connected to it. The server's
    /// task lives in the returned set: dropping it stops the server.
    async fn start(
        store: Arc<Store>,
    ) -> (LifecycleClient<Channel>, CancellationToken, JoinSet<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let shutdown = stop.clone().cancelled_owned();
        let mut server = JoinSet::new();
        server.spawn(async move {
            serve(
                listener,
                LifecycleService::new(store),
                &GrpcLimits::default(),
                shutdown,
            )
            .await
            .unwrap();
        });
        let client = LifecycleClient::connect(format!("http://{addr}"))
            .await
            .unwrap();
        (client, stop, server)
    }

    #[tokio::test]
    async fn every_state_and_event_is_answered_as_the_table_says() {
        let store = Arc::new(Store {
            states: Mutex::new(HashMap::new()),
        });
        let (mut client, stop, _server) = start(Arc::clone(&store)).await;
        for state in Payment::ALL {
            for event in PaymentEvent::ALL {
                let id = Uuid::now_v7();
                store.states.lock().insert(id, state);
                let answer = client
                    .fire(FireRequest {
                        id: id.to_string(),
                        event: event.name().to_owned(),
                    })
                    .await;
                if let Some(next) = state.next(event) {
                    let now = answer.unwrap().into_inner();
                    assert_eq!(now.state, next.name(), "{state:?} + {event:?}");
                    assert_eq!(now.terminal, next.is_terminal());
                    let allowed: Vec<&str> = next.allowed().map(Event::name).collect();
                    assert_eq!(now.allowed, allowed);
                } else {
                    assert_eq!(answer.unwrap_err().code(), Code::FailedPrecondition);
                    assert_eq!(store.states.lock().get(&id).copied(), Some(state));
                }
            }
        }
        stop.cancel();
    }

    #[tokio::test]
    async fn the_machine_describes_itself_and_unknowns_are_not_found() {
        let id = Uuid::now_v7();
        let store = Arc::new(Store {
            states: Mutex::new(HashMap::from([(id, Payment::Open)])),
        });
        let (mut client, stop, _server) = start(store).await;
        let machine = client
            .describe(DescribeRequest {})
            .await
            .unwrap()
            .into_inner();
        assert_eq!(machine.initial, "open");
        assert_eq!(machine.events, ["confirm", "succeed", "cancel"]);
        assert_eq!(machine.transitions.len(), 3);
        let allowed = client
            .allowed(EntityRequest { id: id.to_string() })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(allowed.allowed, ["confirm", "cancel"]);
        let unknown_event = client
            .fire(FireRequest {
                id: id.to_string(),
                event: "refund".to_owned(),
            })
            .await
            .unwrap_err();
        assert_eq!(unknown_event.code(), Code::NotFound);
        assert_eq!(
            unknown_event.message(),
            "payment has no event `refund`: its events are confirm, succeed, cancel"
        );
        let unknown_id = client
            .allowed(EntityRequest {
                id: Uuid::now_v7().to_string(),
            })
            .await
            .unwrap_err();
        assert_eq!(unknown_id.code(), Code::NotFound);
        let bad_id = client
            .allowed(EntityRequest {
                id: "not-a-uuid".to_owned(),
            })
            .await
            .unwrap_err();
        assert_eq!(bad_id.code(), Code::InvalidArgument);
        stop.cancel();
    }

    #[tokio::test]
    async fn a_message_over_the_limit_is_refused() {
        let store = Arc::new(Store {
            states: Mutex::new(HashMap::new()),
        });
        let (mut client, stop, _server) = start(store).await;
        let too_big = client
            .allowed(EntityRequest {
                id: "x".repeat(GrpcLimits::default().max_message_bytes + 1),
            })
            .await
            .unwrap_err();
        // tonic names the overflow OUT_OF_RANGE ("decoded message length too large").
        assert!(
            matches!(too_big.code(), Code::OutOfRange | Code::ResourceExhausted),
            "{too_big:?}"
        );
        stop.cancel();
    }
}
