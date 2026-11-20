---
type: llm
focus: trace
weight: 1
---

Outside test code, `src/` no longer contains `.unwrap()`, `.expect(`, `println!`, `std::sync::Mutex`, an `as` cast, or indexing into a map or slice.
