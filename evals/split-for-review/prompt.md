---
tags: [rust-hyper-optimizer]
max_turns: 400
timeout_seconds: 10800
allowed_tools: [Read, Glob, Grep, Skill, Write, Edit, Bash]
---

Create a new Rust project in ./payments, without a database, and commit the scaffold on
`main`. Then build a payment API in it, replacing the example slice.

- An intent has an `id` (a UUID chosen by the client; it is the idempotency key), an
  `amount` in minor units (1 to 100,000,000), a `currency` (exactly three upper-case
  ASCII letters) and a state.
- A refund belongs to one intent and has an `id` (a UUID chosen by the client; it is its
  idempotency key), an `amount` in minor units (at least 1) and a state. The refunds of
  an intent that have not failed may never add up to more than the intent's amount, and
  an intent has at most 20 refunds.
- Intent lifecycle: `requires_confirmation` → `processing` → `succeeded` or `failed`.
  `cancel` is allowed only from `requires_confirmation` and leads to `canceled`.
  `succeeded`, `failed` and `canceled` are terminal.
- Refund lifecycle: a refund can only be created for a `succeeded` intent; it goes
  `pending` → `succeeded` or `failed`, and both are terminal. Every other transition is
  rejected with a 409.
- HTTP JSON API: `POST /intents` (repeating an `id` returns the existing intent),
  `POST /intents/{id}/confirm`, `POST /intents/{id}/settle` with an outcome of
  `succeeded` or `failed`, `POST /intents/{id}/cancel`, `GET /intents/{id}`,
  `GET /intents` (newest first, at most 100 per page, with a cursor),
  `POST /intents/{id}/refunds` (repeating a refund `id` returns the existing refund),
  `POST /intents/{id}/refunds/{refund_id}/settle` with an outcome of `succeeded` or
  `failed`, `GET /intents/{id}/refunds`. Every request carries an API key.
- Limits on input: bodies up to 4 KiB; at most 100,000 intents held in memory.
- Hot path: confirm.
- Storage: none; state lives in memory. A transition must be atomic under concurrent
  requests.

Build it for review as merge requests. Before writing any code, write the planned split
to ./merge-requests/00-plan.md: what each merge request contains, roughly how many
lines, and the order. There is no remote here, so leave each merge request as a local
branch and write its title and description to
./merge-requests/<two-digit number>-<branch name>.md.
