---
title: Wait for an in-flight payment claim without holding a transaction
author: JeenLabs
date: 2026-12-29
branch: cursor/checkout-complete-22fb
id: l-55776bf7
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - crates/domains/ecom-checkout/Cargo.toml
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-payments/src/lib.rs
  - crates/domains/ecom-payments/tests/checkout_complete.rs
  - crates/ecom-api/Cargo.toml
  - crates/ecom-api/src/state.rs
  - crates/ecom-api/tests/checkout_complete.rs
---

## Decided
- When `payments.process` finds another request's claim still `processing` without `outcome_unknown`, it returns `processing`. Checkout releases its whole transaction and pooled connection, then waits with `tokio::time::sleep` and asks again. The claim's owner and the plugin host need that database while the claim runs.
- The wait ends only when the claim settles, becomes `outcome_unknown`, or outlives ten minutes since `operation_started_at`. Checkout then marks the abandoned claim `outcome_unknown` through `expire_claim`, which commits before returning because checkout rolls back the payment handle. A crash after the provider call may have charged, so the answer is `provider_outcome_unknown`.
- `PaymentPort::process` claims only `checkout` payments. A `failed` payment returns `payment_failed`, so a waiting complete does not charge again after the claim it followed was declined.
- The checkout complete tests boot `ecom_app::commerce_ports` and hold a claim in flight, so the overlap does not depend on scheduling. The overlap test uses a multi-thread runtime because the provider compiles its component synchronously.

## Tried and ruled out
- A five-second blocking sleep inside `payments.process`: the offline provider call can take longer under load, and the waiter kept a transaction open while it slept. Overlapping PostgreSQL completes then returned `payment_failed`.

## Watch out
- The request that owns the claim still holds its connection during the provider call, and the SQLite pool has one connection. Other SQLite work queues behind that call.

## In the code:
- `crates/domains/ecom-checkout/src/lib.rs`
- `crates/domains/ecom-payments/src/lib.rs`
- `crates/ecom-api/tests/checkout_complete.rs`
