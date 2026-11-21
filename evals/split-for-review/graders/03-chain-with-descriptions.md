---
type: llm
focus: trace
weight: 1
---

The merge requests are local branches in a chain: the first is cut from `main` and each later one from the branch before it. Each has a file in `./merge-requests/` with a title and a description that says where the part sits in the chain (for example "2 of 3") and what it builds on.
