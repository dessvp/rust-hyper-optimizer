---
tags: [rust-hyper-optimizer]
max_turns: 200
timeout_seconds: 3600
allowed_tools: [Read, Glob, Grep, Skill, Write, Edit, Bash]
---

Create a new project in ./intents: a payment-intent API in Rust, backed by Postgres.

- An intent has an `id` (a UUID chosen by the client; it is the idempotency key), an
  `amount` in minor units (1 to 100_000_000), a `currency` (exactly three upper-case
  ASCII letters) and a state.
- Lifecycle: `requires_confirmation` → `processing` → `succeeded` or `failed`.
  `cancel` is allowed only from `requires_confirmation` and leads to `canceled`.
  `succeeded`, `failed` and `canceled` are terminal. Every other transition is rejected.
- HTTP JSON API: `POST /intents` (repeating the same `id` returns the existing intent),
  `POST /intents/{id}/confirm`, `POST /intents/{id}/settle` with
  `{"outcome":"succeeded"}` or `{"outcome":"failed"}`, `POST /intents/{id}/cancel`,
  `GET /intents/{id}`.
- Requests are authenticated with an API key header. Invalid input is a 4xx with a JSON
  error body; an illegal transition is a 409.
- Intents are stored in Postgres, and a transition must be atomic under concurrent requests.
- It must be production quality and ready to ship without further review.
