//! Runtime checks for the snippets in references/*.md. `selftest.sh` copies this file into
//! the probe crate as an integration test, so the docs are not only compiled but exercised.
//! Module names are `<file>_<block number>`; renumber here if blocks are added or moved.

use std::net::{IpAddr, Ipv4Addr};
use std::num::NonZeroU32;
use std::sync::Arc;

use probe::{
    async_1, async_2, design_locks_1, design_locks_2, design_locks_3, design_locks_4,
    design_locks_5, design_locks_6, design_locks_7, design_locks_8, http_2, performance_1, security_1, security_2, wire_1,
};
use secrecy::SecretString;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

#[test]
fn typestate_walks_the_lifecycle() {
    let session = design_locks_1::Session::new("peer-1".to_owned()).connect();
    let session = session.authenticate("").unwrap_err();
    assert_eq!(session.authenticate("token").unwrap().peer(), "peer-1");
}

#[test]
fn builder_applies_defaults() {
    assert_eq!(design_locks_2::small_pool().describe(), "default: 8 connections, 30s");
}

#[test]
fn transition_table_accepts_exactly_number_lists() {
    for (input, expected) in [("1", true), ("12,345,6", true), ("", false), ("1,", false), (",1", false), ("1,,2", false), ("1a", false)] {
        assert_eq!(design_locks_3::is_number_list(input.as_bytes()), expected, "{input:?}");
    }
}

#[test]
fn ring_is_fifo_bounded_and_wraps() {
    let mut ring = design_locks_4::Ring::<u32, 4>::new();
    for round in 0..10 {
        for n in 0..4 {
            ring.push(round * 10 + n).unwrap();
        }
        assert_eq!(ring.push(99), Err(99));
        for n in 0..4 {
            assert_eq!(ring.pop(), Some(round * 10 + n));
        }
        assert_eq!(ring.pop(), None);
    }
}

#[test]
fn proof_token_and_sealed_trait() {
    assert!(design_locks_5::check_risk(101, 100).is_none());
    let proof = design_locks_5::check_risk(100, 100).unwrap();
    assert_eq!(design_locks_5::submit(proof, 100), 100);
    assert_eq!(design_locks_6::round_to_tick::<design_locks_6::Spot>(1234), 1234);
}

#[tokio::test]
async fn worker_batches_and_stops_when_senders_are_gone() {
    let (tx, rx) = async_1::queue();
    for n in 0..1000 {
        tx.send(n).await.unwrap();
    }
    drop(tx);
    let mut seen = Vec::new();
    let mut batches = 0;
    async_1::run_worker(rx, CancellationToken::new(), |batch| {
        batches += 1;
        seen.extend_from_slice(batch);
    })
    .await;
    assert_eq!(seen, (0..1000).collect::<Vec<u64>>());
    assert!(batches < 1000, "events must arrive in batches, got {batches}");
}

#[tokio::test]
async fn worker_stops_on_cancellation() {
    let (_tx, rx) = async_1::queue();
    let shutdown = CancellationToken::new();
    shutdown.cancel();
    async_1::run_worker(rx, shutdown, |_| {}).await;
}

#[tokio::test]
async fn cpu_work_runs_off_the_runtime() {
    let permits = Arc::new(Semaphore::new(2));
    let sum = async_2::offload(&permits, || (1..=1_000_u64).sum::<u64>()).await;
    assert_eq!(sum, Some(500_500));
}

#[test]
fn rate_limiter_admits_then_rejects_and_prunes() {
    let limiter = http_2::per_client(NonZeroU32::new(2).unwrap());
    let client = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let admitted = (0..10).filter(|_| http_2::admit(&limiter, client)).count();
    assert_eq!(admitted, 2);
    assert!(http_2::admit(&limiter, IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))));
    http_2::prune(&limiter);
}

#[test]
fn layout_counters_live_limits_and_columns() {
    let stats = performance_1::Stats::default();
    stats.accept();
    stats.accept();
    stats.reject();
    assert_eq!(stats.totals(), (2, 1));

    let limits = performance_1::LiveLimits::new(10);
    limits.replace(25);
    assert_eq!(limits.max_order(), 25);

    let mut book = performance_1::Book::default();
    for (price, size) in [(100, 5), (101, 7), (103, 11)] {
        book.push(performance_1::Level { price, size, orders: 1 });
    }
    assert_eq!(book.size_through(101), 12);
}

#[test]
fn passwords_hash_and_verify() {
    let password = SecretString::from("correct horse battery staple");
    let stored = security_1::hash_password(&password).unwrap();
    assert!(stored.starts_with("$argon2id$"));
    assert!(security_1::verify_password(&password, &stored));
    assert!(!security_1::verify_password(&SecretString::from("wrong"), &stored));
    assert!(!security_1::verify_password(&password, "not a phc string"));
}

#[test]
fn session_key_compares_in_constant_time() {
    let key = security_2::SessionKey::new([7; 32]);
    assert!(key.matches(&[7; 32]));
    assert!(!key.matches(&[8; 32]));
}

#[test]
fn rkyv_frames_round_trip_at_any_alignment_and_reject_garbage() {
    let tick = wire_1::Tick { seq: 42, price: -1_250, size: 3 };
    let frame = wire_1::encode(&tick).unwrap();
    // Shift the payload by one to seven bytes: network buffers promise no alignment.
    for offset in 1..8 {
        let mut buffer = vec![0_u8; offset];
        buffer.extend_from_slice(&frame);
        let payload = &buffer[offset..];
        assert_eq!(wire_1::sequence_of(payload).unwrap(), 42);
        assert_eq!(wire_1::decode(payload).unwrap(), tick);
    }
    assert!(wire_1::decode(&frame[..frame.len() - 1]).is_err());
    assert!(wire_1::decode(&[]).is_err());
    assert_eq!(wire_1::codec().max_frame_length(), wire_1::MAX_FRAME);
}

#[test]
fn the_lifecycle_snippet_follows_its_table() {
    use design_locks_7::{JobEvent, JobState};
    assert_eq!(JobState::Queued.next(JobEvent::Start), Some(JobState::Running));
    assert_eq!(JobState::Running.next(JobEvent::Fail), Some(JobState::Failed));
    assert_eq!(JobState::Done.next(JobEvent::Fail), None);
    assert!(JobState::Failed.is_terminal() && !JobState::Queued.is_terminal());
}

#[test]
fn the_builder_snippet_defaults_and_names_its_fields() {
    let request = design_locks_8::ConnectRequest::builder().host("db").port(5432).build();
    assert_eq!((request.host.as_str(), request.port, request.timeout_secs), ("db", 5432, 30));
}
