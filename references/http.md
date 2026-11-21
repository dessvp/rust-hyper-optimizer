# HTTP and gRPC

## Server

`example/crates/adapters/src/http.rs` and the files beside it are the reference. Keep
their shape:

1. **Middleware order is fixed, outermost first**: observability → one error format →
   global concurrency limit with load shedding (`503`) → request deadline (`504`) → body
   size cap (`413`) → authentication. Traffic is rejected as early and as cheaply as
   possible.
2. **Every error has the same JSON body** (`code`, `message`), whoever produced it. The
   `uniform_errors` layer rewrites the ones that never reach a handler — unknown route,
   wrong method, oversized body, missed deadline — so clients branch on `code` alone.
   Test it with real request headers: a body-limit test that sends no `content-length`
   exercises a different code path from every real client.
3. **A protected handler takes `Authenticated`** as an argument. The token can only be
   created by the auth middleware, so an unguarded route cannot serve the handler.
4. **Request bodies go through `ApiJson<T>`**, not `axum::Json<T>`. It requires a JSON
   content type and a top-level object. serde accepts a positional array wherever a
   struct is expected (`["id", 10, "USD"]`), which sidesteps field names and
   `deny_unknown_fields`; `ApiJson` rejects it. `ApiPath` and `ApiQuery` do the same job
   for path and query parameters, in the API's error format.
5. **Wire types never enter the domain.** `#[serde(deny_unknown_fields)]` DTO →
   `TryFrom<Dto> for DomainType` → the handler works with domain types only. A repeated
   request for the same id is answered from the stored value.
6. **Responses borrow**: serialise a view struct of `&str`/`Copy` fields straight from the
   domain value (`OrderView`), no intermediate owned copy.
7. **Errors**: one `ApiError` enum with `IntoResponse`. Internal causes are logged with
   `ApiError::internal(&error)`, which records the whole cause chain (`ErrorChain`), and
   are never sent to the client. Validation messages shown to clients come from the
   newtype's error; wrap them if their wording is part of your API.
8. **Metric labels are bounded**: method (known set), route *template* via `MatchedPath`,
   status class. Never ids, raw paths, or user input.
9. **Health and metrics live on a second listener** (`ops_router`, `APP_OPS_ADDR`), bound
   to loopback or an internal network. The public router has no `/metrics`.
10. **Shutdown is graceful**: `serve` stops accepting on a `CancellationToken`, drains
    with a deadline, and `app` joins every task. Startup failures are one structured `fatal` log line with the
    cause chain, and a non-zero exit code.

### Below the router

Limits in middleware only apply once a request has arrived. A client that opens a
connection and sends nothing, or sends a request head one byte a minute, never reaches
them. `serve` in `example/crates/adapters/src/http/server.rs` drives hyper directly, with
`ServerLimits`:

- **a connection cap**: at the cap the server stops accepting and the kernel backlog
  absorbs the burst;
- **a request-head deadline** that starts when the server begins waiting, so a slow
  client, a silent one, and an idle keep-alive connection are closed by the same clock;
- **caps on header count and head size** (`431`);
- **every connection a tracked task**, drained with a deadline on shutdown.

Do not replace it with `axum::serve`, which has none of these and spawns connections it
never joins. The listener speaks HTTP/1.1 with keep-alive on purpose: hyper's protocol
auto-detection waits for the first bytes with no deadline. Terminate TLS and HTTP/2 at the
proxy in front. The tests in `example/crates/adapters/tests/http_server.rs` hold each
bound against a real socket.

gRPC with `tonic` takes the same `tower` layers (`Server::builder().layer(stack)`), with
`RESOURCE_EXHAUSTED` in place of `503` and `max_decoding_message_size` as the body cap.

## Client

One client per upstream, built once and cloned (cloning shares the connection pool).
Every wait has a bound, and the response body is capped: an upstream is untrusted input too.

```rust
use std::time::Duration;

use backon::{ExponentialBuilder, Retryable};

/// Largest response body accepted from the upstream.
const MAX_BODY: usize = 1024 * 1024;

/// Why a fetch failed.
#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    /// Transport, TLS, timeout or HTTP status error.
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    /// The upstream sent more than the allowed number of bytes.
    #[error("response body exceeds {MAX_BODY} bytes")]
    TooLarge,
}

/// Makes ring the process-wide rustls provider. Idempotent.
pub fn install_crypto_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        // Losing a race to another thread is fine: a provider is installed either way.
        rustls::crypto::ring::default_provider().install_default().ok();
    }
}

/// Builds the shared client: pooled connections, TLS 1.3 only, every wait bounded.
pub fn http_client() -> Result<reqwest::Client, reqwest::Error> {
    install_crypto_provider();
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .read_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
        .pool_idle_timeout(Duration::from_secs(60))
        .pool_max_idle_per_host(32)
        .tcp_nodelay(true)
        .https_only(true)
        .tls_version_min(reqwest::tls::Version::TLS_1_3)
        .build()
}

async fn get_once(client: &reqwest::Client, url: &str) -> Result<Vec<u8>, FetchError> {
    let mut response = client.get(url).send().await?.error_for_status()?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len().saturating_add(chunk.len()) > MAX_BODY {
            return Err(FetchError::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn is_transient(error: &FetchError) -> bool {
    match error {
        FetchError::Http(error) => {
            error.is_timeout()
                || error.is_connect()
                || error.status().is_some_and(|status| status.is_server_error())
        }
        FetchError::TooLarge => false,
    }
}

/// GET with exponential backoff and jitter.
///
/// Retrying is only safe for idempotent requests. A `POST` may be retried only with an
/// `Idempotency-Key` the server honours.
pub async fn get_with_retry(client: &reqwest::Client, url: &str) -> Result<Vec<u8>, FetchError> {
    let backoff = ExponentialBuilder::default()
        .with_jitter()
        .with_min_delay(Duration::from_millis(50))
        .with_max_delay(Duration::from_secs(2))
        .with_max_times(3);
    (|| get_once(client, url)).retry(backoff).when(is_transient).await
}
```

`reqwest` also has `ClientBuilder::retry` with a retry *budget* per host (caps the extra
load retries can add). It has no backoff, so use it together with the above when an
upstream is shared by many callers. A circuit breaker is a three-state machine
(closed → open → half-open): write it as a pattern-B state machine in `domain`.

## Rate limiting

Keys come from clients, so the limiter's memory is attacker-controlled unless it is pruned.

```rust
use core::net::IpAddr;
use core::num::NonZeroU32;

use governor::{DefaultKeyedRateLimiter, Quota, RateLimiter};

/// A limiter with one token bucket per client address.
#[must_use]
pub fn per_client(requests_per_second: NonZeroU32) -> DefaultKeyedRateLimiter<IpAddr> {
    RateLimiter::keyed(Quota::per_second(requests_per_second))
}

/// `true` if `client` may proceed; reject with `429` otherwise.
#[must_use]
pub fn admit(limiter: &DefaultKeyedRateLimiter<IpAddr>, client: IpAddr) -> bool {
    limiter.check_key(&client).is_ok()
}

/// Drops idle buckets. Call from a periodic supervised task so memory stays bounded.
pub fn prune(limiter: &DefaultKeyedRateLimiter<IpAddr>) {
    limiter.retain_recent();
    limiter.shrink_to_fit();
}
```

## mTLS between services

Internal service-to-service traffic proves both ends: the server requires a client
certificate signed by the internal CA, and the client presents one. Use TLS 1.3 only, with
the `ring` provider the rest of the stack uses.

```rust
use std::sync::Arc;

use rustls::crypto::ring::default_provider;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{VerifierBuilderError, WebPkiClientVerifier};
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use thiserror::Error;

/// Why a TLS configuration could not be built.
#[derive(Debug, Error)]
pub enum MtlsError {
    /// A CA certificate was not usable.
    #[error("CA certificate rejected: {0}")]
    Root(#[source] rustls::Error),
    /// The client verifier could not be built.
    #[error("client verifier: {0}")]
    Verifier(#[source] VerifierBuilderError),
    /// The protocol versions or the certificate and key were rejected.
    #[error("TLS configuration: {0}")]
    Config(#[source] rustls::Error),
}

fn roots(ca: Vec<CertificateDer<'static>>) -> Result<RootCertStore, MtlsError> {
    let mut store = RootCertStore::empty();
    for certificate in ca {
        store.add(certificate).map_err(MtlsError::Root)?;
    }
    Ok(store)
}

/// A server that only talks to clients holding a certificate signed by `client_ca`.
pub fn server_config(
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
    client_ca: Vec<CertificateDer<'static>>,
) -> Result<Arc<ServerConfig>, MtlsError> {
    let provider = Arc::new(default_provider());
    let verifier = WebPkiClientVerifier::builder_with_provider(
        Arc::new(roots(client_ca)?),
        Arc::clone(&provider),
    )
    .build()
    .map_err(MtlsError::Verifier)?;
    let config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(MtlsError::Config)?
        .with_client_cert_verifier(verifier)
        .with_single_cert(chain, key)
        .map_err(MtlsError::Config)?;
    Ok(Arc::new(config))
}

/// A client that trusts `server_ca` and presents its own certificate.
pub fn client_config(
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
    server_ca: Vec<CertificateDer<'static>>,
) -> Result<Arc<ClientConfig>, MtlsError> {
    let config = ClientConfig::builder_with_provider(Arc::new(default_provider()))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(MtlsError::Config)?
        .with_root_certificates(roots(server_ca)?)
        .with_client_auth_cert(chain, key)
        .map_err(MtlsError::Config)?;
    Ok(Arc::new(config))
}
```

Hand the server config to the listener (`tokio-rustls` or the server loop's TLS acceptor) and
the client config to `reqwest` with `ClientBuilder::use_preconfigured_tls`. Keep the CA, the
chain and the key out of logs (`secrecy`), and rotate them by building a new config and
swapping it with `arc-swap`.
