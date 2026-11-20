//! Hot-path benchmark for the order state machine.
//!
//! `cargo bench -p domain -- --save-baseline before`, change one thing, then
//! `cargo bench -p domain -- --baseline before`. Keep the change only if it wins.

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use domain::{OrderEvent, OrderState, Quantity, transition};

fn bench_transition(c: &mut Criterion) {
    let fill = OrderEvent::Fill(Quantity::try_new(1).unwrap());

    c.bench_function("transition/fill", |b| {
        b.iter(|| {
            transition(
                black_box(OrderState::PartiallyFilled),
                black_box(1_000),
                black_box(10),
                black_box(fill),
            )
        });
    });

    c.bench_function("transition/terminal_reject", |b| {
        b.iter(|| {
            transition(
                black_box(OrderState::Filled),
                black_box(1_000),
                black_box(1_000),
                black_box(OrderEvent::Cancel),
            )
        });
    });
}

criterion_group!(benches, bench_transition);
criterion_main!(benches);
