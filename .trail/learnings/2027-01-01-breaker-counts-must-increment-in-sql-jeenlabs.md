---
title: Breaker counts must increment in SQL and checkout must not open a second SQLite connection
author: JeenLabs
date: 2027-01-01
branch: cursor/plugin-failure-policy-22fb
id: l-5cf62e8a
scope: repo
status: active
src: agent
touches:
  - crates/ecom-plugin-host/build.rs
  - crates/ecom-plugin-host/src/extensions.rs
  - crates/ecom-plugin-host/src/lib.rs
  - crates/ecom-plugin-host/src/package.rs
  - crates/ecom-plugin-host/src/policy.rs
  - crates/ecom-plugin-host/tests/host.rs
---

## Decided
- Increment `plugin_circuit_breakers.failure_count` with `failure_count = failure_count + 1` and lock the row (`FOR UPDATE` on PostgreSQL). Open the breaker only from that stored count. A read, add-one, and write-back lost concurrent traps on PostgreSQL.
- While SQLite checkout holds the cart transaction, do not open a second connection for `store_plugins`, policy overrides, or the breaker. Use `current_enabled_plugins()`, and record the breaker after that transaction ends.
- A job policy of `fail` returns a fatal job error so the outbox row is marked failed. `retry` stays on the retry policy.
- A shipping calculator fallback calls the configured alternative or another installed calculator. A suspended delivery provider with fallback still calls the alternative.
- When the breaker opens, set `retry_at`. After that time, a conditional update claims one half-open probe. Success closes the breaker and restores `enabled`. A failed probe opens it again.

## Tried and ruled out
- Reading the failure count, adding one in memory, and writing it back: eight concurrent PostgreSQL traps stored 7, 5, or 6, and a store could stay enabled after five failures.
- Reading `store_plugins` or writing the breaker on another SQLite connection while checkout held the cart write: `checkout_requirements` hung.
- Returning a normal plugin error for a fail-policy job: the worker retried every non-fatal plugin-job error and left the outbox row pending.

In the code: `crates/ecom-plugin-host/src/policy.rs` (`update_breaker`, `gate_call`, `claim_probe`, `sqlite_checkout_holds_connection`), `crates/ecom-plugin-host/src/extensions.rs` (`after_call`, `calculator_fallback`, `checkout_requirements`), `crates/ecom-plugin-host/src/lib.rs` (`invoke_provider`).
