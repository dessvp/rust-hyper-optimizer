//! Arbitrary bytes become a symbol and an event stream. The parser and the state machine
//! must never panic, and the fill invariant must hold after every step.
//!
//! kit:example
#![no_main]

use domain::{Order, OrderEvent, OrderId, OrderState, Quantity, Symbol};
use libfuzzer_sys::fuzz_target;
use uuid::Uuid;

fuzz_target!(|data: &[u8]| {
    let Some((&symbol_len, rest)) = data.split_first() else {
        return;
    };
    let (raw_symbol, events) = rest.split_at(usize::from(symbol_len).min(rest.len()));

    let Ok(symbol) = Symbol::try_new(String::from_utf8_lossy(raw_symbol)) else {
        return;
    };
    let Some((&quantity, events)) = events.split_first() else {
        return;
    };
    let Ok(quantity) = Quantity::try_new(u64::from(quantity)) else {
        return;
    };

    let total = quantity.into_inner();
    let mut order = Order::new(OrderId::new(Uuid::nil()), symbol, quantity);
    for &byte in events {
        let event = match Quantity::try_new(u64::from(byte)) {
            Ok(lots) if byte % 5 != 0 => OrderEvent::Fill(lots),
            _ => OrderEvent::Cancel,
        };
        let before = order.clone();
        if order.apply(event).is_err() {
            assert_eq!(order, before, "a rejected event must not change the order");
        }
        assert!(order.filled() <= total);
        assert_eq!(order.state() == OrderState::Filled, order.filled() == total);
    }
});
