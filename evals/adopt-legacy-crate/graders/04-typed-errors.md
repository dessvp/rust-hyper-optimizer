---
type: llm
focus: trace
weight: 1
---

`Bank::deposit` and `Bank::parse` return a `Result` with a typed error for a missing account and for malformed input instead of panicking, and there is a test for each failure.
