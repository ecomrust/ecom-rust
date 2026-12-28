---
title: Nested Store routes fingerprint the path after the surface prefix
author: JeenLabs
date: 2026-12-28
branch: cursor/channel-idempotency-22fb
id: l-8f56ca4c
scope: repo
status: active
src: agent
touches:
  - crates/ecom-api/tests/idempotency.rs
  - crates/ecom-api/src/middleware.rs
---

## Decided
- Idempotency fingerprints use `Request` URI path as the nested router sees it. For `POST /api/v1/store/carts` that path is `/carts`, because the surface router is nested under `/api/v1/store`.
## Watch out
- A test that seeds an in-progress row must hash `/carts`, or the live request returns `idempotency_key_reused` instead of `idempotency_key_in_progress`.
## In the code:
- `crates/ecom-api/src/middleware.rs` fingerprint path
- `crates/ecom-api/tests/idempotency.rs` `insert_live_claim`
