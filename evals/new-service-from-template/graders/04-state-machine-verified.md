---
type: llm
focus: trace
weight: 1
---

The domain crate models the intent lifecycle as an enum state machine with one transition function, and has both a property test over arbitrary event sequences and a `#[kani::proof]` for it.
