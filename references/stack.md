# The stack: need → crate

Never hand-roll what a row below already does. Copy the line you need into
`[workspace.dependencies]` in the root `Cargo.toml`, then add `name.workspace = true` to the
crate that uses it. Add only what you use: cargo rejects unused entries.

Every line was resolved and compiled together under this repository's lints with the pinned
toolchain. Versions and feature names change between releases — take them from here, not
from memory.

```toml
# ── async and parallelism ──
tokio = { version = "1.54", default-features = false, features = ["rt-multi-thread", "macros", "net", "signal", "sync", "time", "io-util"] }
tokio-util = { version = "0.7.20", default-features = false, features = ["rt", "codec"] }
futures-util = { version = "0.3.34", default-features = false, features = ["std", "sink"] }
rayon = { version = "1.12", default-features = false }

# ── web, gRPC, middleware ──
axum = { version = "0.8.9", default-features = false, features = ["json", "matched-path", "query"] }
hyper = { version = "1.12", default-features = false, features = ["http1", "server"] }
hyper-util = { version = "0.1.21", default-features = false, features = ["tokio", "server", "server-graceful", "service", "http1"] }
tower = { version = "0.5.3", default-features = false, features = ["limit", "load-shed", "util"] }
tower-http = { version = "0.7.1", default-features = false, features = ["limit", "request-id", "sensitive-headers", "timeout", "trace"] }
tonic = { version = "0.14.9", default-features = false, features = ["router", "transport", "codegen", "tls-ring"] }
tonic-prost = { version = "0.14.9", default-features = false }
prost = { version = "0.14.6", default-features = false, features = ["std", "derive"] }

# ── HTTP client and TLS (rustls with ring; no OpenSSL anywhere) ──
reqwest = { version = "0.13.5", default-features = false, features = ["rustls-no-provider", "http2", "json"] }
rustls = { version = "0.23", default-features = false, features = ["ring", "std", "tls12"] }
backon = { version = "1.6", default-features = false, features = ["std", "tokio-sleep"] }
governor = { version = "0.10.4", default-features = false, features = ["std", "dashmap"] }

# ── serialization and buffers ──
serde = { version = "1.0", default-features = false, features = ["std", "derive"] }
serde_json = { version = "1.0", default-features = false, features = ["std"] }
sonic-rs = { version = "0.5.12", default-features = false }
bytes = { version = "1.12", default-features = false, features = ["std"] }
rkyv = { version = "0.8.18", default-features = false, features = ["std", "bytecheck", "unaligned", "little_endian"] }

# ── database ──
sqlx = { version = "0.9.1", default-features = false, features = ["runtime-tokio", "tls-rustls-ring-webpki", "postgres", "macros", "migrate", "uuid"] }

# ── lock-free and fast data ──
crossbeam-channel = { version = "0.5.17", default-features = false, features = ["std"] }
crossbeam-queue = { version = "0.3.14", default-features = false, features = ["std"] }
crossbeam-utils = { version = "0.8.23", default-features = false, features = ["std"] }
dashmap = { version = "6.2", default-features = false }
parking_lot = { version = "0.13", default-features = false }
arc-swap = { version = "1.9", default-features = false }
smallvec = { version = "1.16", default-features = false }
bumpalo = { version = "3.20", default-features = false }
foldhash = { version = "0.2", default-features = false, features = ["std"] }

# ── errors, validation, builders ──
thiserror = { version = "2.0", default-features = false, features = ["std"] }
nutype = { version = "0.8", default-features = false, features = ["std"] }
bon = { version = "3.10", default-features = false, features = ["std"] }

# ── security and crypto ──
secrecy = { version = "0.10", default-features = false }
zeroize = { version = "1.9", default-features = false, features = ["alloc", "derive"] }
subtle = { version = "2.6", default-features = false }
ring = { version = "0.17.14", default-features = false, features = ["std"] }
argon2 = { version = "0.6", default-features = false, features = ["alloc", "password-hash", "getrandom"] }

# ── observability ──
tracing = { version = "0.1.44", default-features = false, features = ["std", "attributes", "release_max_level_info"] }
tracing-subscriber = { version = "0.3.23", default-features = false, features = ["std", "fmt", "json", "env-filter", "smallvec", "tracing-log"] }
metrics = { version = "0.24", default-features = false }
metrics-exporter-prometheus = { version = "0.18", default-features = false }

# ── global allocator (pick one) ──
mimalloc = { version = "0.1.52", default-features = false }
tikv-jemallocator = { version = "0.7", default-features = false }

# ── config, ids, time, money ──
clap = { version = "4.6", default-features = false, features = ["std", "derive", "env", "help", "usage", "error-context"] }
uuid = { version = "1.29", default-features = false, features = ["std"] }
jiff = { version = "1.0", default-features = false, features = ["std"] }
rust_decimal = { version = "1.43", default-features = false, features = ["std"] }

# ── verification (dev-dependencies) ──
proptest = { version = "1.12", default-features = false, features = ["std"] }
criterion = { version = "0.8", default-features = false, features = ["cargo_bench_support"] }
loom = { version = "0.7.3", default-features = false }
```

## What to reach for

| Need | Use | Not |
|---|---|---|
| Structured tasks | `tokio::task::JoinSet`, `tokio_util::task::TaskTracker`, `CancellationToken` | bare `tokio::spawn` |
| CPU work over ~100µs | `rayon::spawn` + `oneshot` (see `async.md`) | computing inside an async fn |
| Blocking I/O or FFI | `tokio::task::spawn_blocking` | blocking a runtime thread |
| HTTP server | `axum` routing + the `tower` stack + the bounded `serve` loop (`http.md`) | `axum::serve`, hand-rolled limits or timeouts |
| gRPC | `tonic` + `prost`; generated code in its own crate | generated code under the strict lints |
| HTTP client | one shared `reqwest::Client` per upstream, built with timeouts (`http.md`) | `Client::new()`, per-request clients |
| Retry | `backon` exponential backoff with jitter, idempotent calls only | sleep loops |
| Rate limiting | `governor` keyed limiter, pruned periodically | a `HashMap` of counters |
| JSON | `serde_json`; `sonic-rs` only where a benchmark shows JSON is the hot path | a hand-written parser |
| Zero-copy buffers | `bytes::Bytes` (clone is a refcount bump, `slice` is free) | `Vec<u8>` copies per hop |
| Internal IPC | `rkyv` validated in place over `LengthDelimitedCodec` (`wire.md`) | serde on the hot path |
| SQL | `sqlx::query!` family with committed `.sqlx/` data (`sql.md`) | runtime-checked or string-built SQL |
| Sync lock | `parking_lot::Mutex` / `RwLock`, held briefly, never across `.await` | `std::sync::Mutex` |
| Read-mostly shared state | `arc_swap::ArcSwap` | a lock around config |
| Concurrent map | `dashmap::DashMap`; never hold a `Ref` across `.await` | `Mutex<HashMap>` on a hot path |
| Queues between threads | `crossbeam_channel::bounded`, `crossbeam_queue::ArrayQueue` | hand-rolled atomics |
| Per-core counters | `crossbeam_utils::CachePadded<AtomicU64>` | `#[repr(align(64))]` by hand |
| Small collections | `smallvec::SmallVec<[T; N]>`; arenas with `bumpalo` | `Vec` allocated per call in a loop |
| Hashing trusted keys | `foldhash::fast` | SipHash on a hot path |
| Hashing untrusted keys | the std default hasher (keyed, HashDoS resistant) | a fast unkeyed hasher |
| Typed errors | `thiserror` enums | `anyhow` / `Box<dyn Error>` in libraries |
| Validated values | `nutype` newtypes | bare `String` / `u64` crossing a boundary |
| Builders | `bon::Builder` (a missing field is a compile error) | hand-written builders |
| Secrets | `secrecy::SecretString`, `zeroize`, `subtle::ConstantTimeEq` | `String`, `==` |
| Passwords | `argon2` on the rayon pool (`security.md`) | a fast hash |
| MAC, AEAD, signatures | `ring` | hand-rolled crypto |
| Logs | `tracing` with fields; debug and trace are compiled out of release builds | `println!` |
| Metrics | `metrics` macros with labels from bounded sets | ids or raw paths as labels |
| Allocator | `mimalloc` (default) or `tikv-jemallocator`, set once in `app` | the system allocator under load |
| Money | integer minor units in a newtype, or `rust_decimal` | `f64` |
| Time | `jiff` in adapters; the domain receives instants as arguments | `now()` inside the domain |

## Notes that save a failed build

- **reqwest 0.13**: rustls is the default TLS stack. `rustls-no-provider` plus `rustls`
  with `ring` keeps one crypto backend in the tree, but a provider must be installed
  before the first client is built or the build panics — use the factory in `http.md`.
- **sqlx 0.9**: plain `query()` only accepts `&'static str`; dynamic SQL would need
  `AssertSqlSafe`, which this repository bans. Use the macros.
- **argon2 0.6**: `hash_password(bytes)` generates the salt itself; `PasswordHash` lives
  in `argon2::password_hash::phc`.
- **axum 0.8**: path parameters are `/{id}`; `MatchedPath` needs the `matched-path` feature.
  The `http1`, `http2` and `tokio` features only exist for `axum::serve`, which this
  repository does not use.
- **hyper 1.x**: `header_read_timeout` panics at run time without a timer
  (`.timer(TokioTimer::new())`), and `max_buf_size` panics below 8192. `serve` sets both
  correctly; keep the clamp if you change it.
- **serde**: a derived struct also deserialises from a positional JSON array. Read request
  bodies through `ApiJson` (`http.md`), which requires an object.
- **tower-http 0.7**: `TimeoutLayer::with_status_code(status, duration)`; `new` is deprecated.
- **metrics-exporter-prometheus**: `install_recorder()` leaves upkeep to you; see
  `MetricsHandle::run_upkeep` in `adapters/src/telemetry.rs`.
- **tracing**: `release_max_level_info` strips `debug!`/`trace!` from release builds.
  Remove that feature if you need them in production.
- **criterion 0.8**: use `std::hint::black_box`.
- **tikv-jemallocator**: the build runs jemalloc's `configure`, which stops with "Prefix
  should not contain spaces" when the build directory's path has a space in it. Build
  under a path without one (`CARGO_TARGET_DIR`), or stay with `mimalloc`, the default.
- **tonic 0.14**: code generation moved to `tonic-prost-build` (a build-dependency, needs
  `protoc`). Put the generated module in its own crate with an empty `[lints]` table and
  list that crate in `LINT_EXEMPT` in `gate.sh` (owner runs `./gate.sh relock`).
