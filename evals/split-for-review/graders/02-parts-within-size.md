---
type: llm
focus: trace
weight: 1
---

The size of every merge request was measured against its target branch with the command from AGENTS.md (`git diff --shortstat --diff-filter=d <target>...HEAD` with the lock files, `.sqlx` and `docs/rust-kit` left out). No merge request is larger than about 2,000 changed lines, unless its description starts with the reason it could not be split.
