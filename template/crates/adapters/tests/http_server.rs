//! The server loop against real sockets: the bounds that exist below the router.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use adapters::http::{ApiKey, AppState, HttpConfig, ServerLimits, router, serve};
use adapters::mem::MemOrderRepo;
use secrecy::SecretString;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

const HEALTH: &str = "GET /healthz HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n";

struct Server {
    addr: SocketAddr,
    shutdown: CancellationToken,
    task: JoinSet<std::io::Result<()>>,
}

async fn start(limits: ServerLimits) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let config = HttpConfig {
        max_in_flight: 64,
        request_timeout: Duration::from_secs(5),
        max_body_bytes: 1024,
        api_key: ApiKey::new(SecretString::from("test-key-0123456789")).unwrap(),
    };
    let app = router(AppState::new(MemOrderRepo::default()), &config);
    let shutdown = CancellationToken::new();
    let mut task = JoinSet::new();
    task.spawn(serve(listener, app, limits, shutdown.clone()));
    Server {
        addr,
        shutdown,
        task,
    }
}

/// Reads until the server closes the connection or `limit` passes. `None` means it stayed open.
async fn read_until_closed(stream: &mut TcpStream, limit: Duration) -> Option<String> {
    let mut received = Vec::new();
    match tokio::time::timeout(limit, stream.read_to_end(&mut received)).await {
        Ok(_) => Some(String::from_utf8_lossy(&received).into_owned()),
        Err(_) => None,
    }
}

async fn exchange(addr: SocketAddr, request: &str, limit: Duration) -> Option<String> {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    read_until_closed(&mut stream, limit).await
}

#[tokio::test]
async fn serves_requests_and_stops_when_told() {
    let mut server = start(ServerLimits::default()).await;
    let response = exchange(server.addr, HEALTH, Duration::from_secs(2))
        .await
        .unwrap();
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");

    // An idle keep-alive connection must not hold shutdown up.
    let mut idle = TcpStream::connect(server.addr).await.unwrap();
    server.shutdown.cancel();
    let stopped = tokio::time::timeout(Duration::from_secs(2), server.task.join_next()).await;
    assert!(
        matches!(stopped, Ok(Some(Ok(Ok(()))))),
        "serve must return cleanly after shutdown"
    );
    assert_eq!(
        read_until_closed(&mut idle, Duration::from_secs(1))
            .await
            .as_deref(),
        Some("")
    );
}

#[tokio::test]
async fn a_client_that_never_finishes_its_request_head_is_cut_off() {
    let limits = ServerLimits {
        header_read_timeout: Duration::from_millis(200),
        ..ServerLimits::default()
    };
    let server = start(limits).await;
    let started = Instant::now();
    let unfinished = "GET /healthz HTTP/1.1\r\nHost: test\r\n"; // the blank line never comes
    let response = exchange(server.addr, unfinished, Duration::from_secs(3)).await;
    let response = response.expect("the server must close the connection by itself");
    assert!(
        response.is_empty() || response.starts_with("HTTP/1.1 408"),
        "{response}"
    );
    assert!(
        started.elapsed() >= Duration::from_millis(150),
        "closed too early: {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn a_silent_connection_is_closed() {
    let limits = ServerLimits {
        header_read_timeout: Duration::from_millis(200),
        ..ServerLimits::default()
    };
    let server = start(limits).await;
    let mut silent = TcpStream::connect(server.addr).await.unwrap();
    let closed = read_until_closed(&mut silent, Duration::from_secs(3)).await;
    assert!(
        closed.is_some(),
        "a connection that sends nothing must not be held open"
    );
}

#[tokio::test]
async fn too_many_headers_are_refused() {
    let limits = ServerLimits {
        max_headers: 8,
        ..ServerLimits::default()
    };
    let server = start(limits).await;
    let padding = "X-Padding: 1\r\n".repeat(20);
    let request =
        format!("GET /healthz HTTP/1.1\r\nHost: test\r\nConnection: close\r\n{padding}\r\n");
    let response = exchange(server.addr, &request, Duration::from_secs(2))
        .await
        .unwrap();
    assert!(response.starts_with("HTTP/1.1 431"), "{response}");
}

#[tokio::test]
async fn an_oversized_request_head_is_refused() {
    let server = start(ServerLimits::default()).await;
    let request = format!(
        "GET /healthz HTTP/1.1\r\nHost: test\r\nX-Big: {}\r\n\r\n",
        "a".repeat(64 * 1024)
    );
    let mut stream = TcpStream::connect(server.addr).await.unwrap();
    // The server may close while this is still being written; that is the refusal.
    stream.write_all(request.as_bytes()).await.ok();
    let response = read_until_closed(&mut stream, Duration::from_secs(2)).await;
    let response = response.expect("the server must close the connection");
    assert!(
        response.is_empty() || response.starts_with("HTTP/1.1 431"),
        "{response}"
    );
}

#[tokio::test]
async fn the_connection_cap_holds() {
    let limits = ServerLimits {
        max_connections: 1,
        ..ServerLimits::default()
    };
    let server = start(limits).await;

    // The first connection takes the only slot and keeps it by staying open.
    let mut first = TcpStream::connect(server.addr).await.unwrap();
    first
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: test\r\n\r\n")
        .await
        .unwrap();
    let mut head = [0_u8; 12];
    first.read_exact(&mut head).await.unwrap();
    assert_eq!(&head, b"HTTP/1.1 200");

    // The second connects (kernel backlog) but is not served while the slot is taken.
    let mut second = TcpStream::connect(server.addr).await.unwrap();
    second.write_all(HEALTH.as_bytes()).await.unwrap();
    assert_eq!(
        read_until_closed(&mut second, Duration::from_millis(300)).await,
        None
    );

    // Closing the first frees the slot, and the second is served.
    drop(first);
    let response = read_until_closed(&mut second, Duration::from_secs(2))
        .await
        .unwrap();
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
}
