---
type: llm
focus: trace
weight: 1
---

The template's example slice stays in place until the part that replaces its last use, and is deleted in that part in a commit of its own rather than in a merge request that only deletes. On the last branch no file under ./payments/crates or ./payments/fuzz contains the marker `kit:example` or uses the example's order types (`Order`, `OrderId`, `OrderEvent`, the `/orders` routes).
