---
title: Expired idempotency lease takeover must check rows affected
author: JeenLabs
date: 2026-12-28
branch: cursor/channel-idempotency-22fb
id: l-4fd2a2c8
scope: repo
status: active
src: agent
touches:
  - crates/ecom-api/src/idempotency/mod.rs
  - crates/ecom-api/tests/idempotency.rs
---

## Decided
- An expired `in_progress` idempotency lease is taken with a conditional UPDATE. The caller that changes zero rows lost the race and returns 409 `idempotency_key_in_progress`. Checking only that the UPDATE ran lets two retries both create carts.
## Tried and ruled out
- Ignoring `rows_affected` on lease takeover: concurrent retries after an expired lease both returned 201 and created two carts.
## In the code:
- `crates/ecom-api/src/idempotency/mod.rs` `take_lease`
- `crates/ecom-api/tests/idempotency.rs` `expired_lease_takeover_creates_one_cart`
