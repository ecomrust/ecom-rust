---
title: Checkout payment lookup must follow the draft order
author: JeenLabs
date: 2026-12-29
branch: cursor/checkout-complete-22fb
id: l-fc2ef1b3
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-inventory/src/lib.rs
  - crates/domains/ecom-payments/src/lib.rs
  - crates/domains/ecom-payments/tests/checkout_complete.rs
  - crates/ecom-api/src/error.rs
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/surfaces/admin/catalog.rs
  - crates/ecom-api/src/surfaces/admin/mod.rs
  - crates/ecom-api/src/surfaces/store/mod.rs
  - crates/ecom-api/tests/auth.rs
---

## Decided
- After prepare, `payments.cart_id` is null and `order_id` is the draft. `has_checkout_payment` looks up the cart id or the draft order for that cart. A retry that only checks `cart_id` returns `checkout_incomplete` even though the payment already exists.
- Replay resumes finalize when the draft already has a `pending` or `completed` payment. Offline authorize leaves `pending`, and that is success for finalize.
- An overlapping complete can see the winner's claim as `processing` before the outcome is written. `payments.process` waits for that claim to settle unless `outcome_unknown` is set. A lost claim (`UPDATE` matched no row) does not invoke the provider again.

## Tried and ruled out
- Looking up payments only by `payments.cart_id`: after prepare the column is null, so a second complete returned 422 `checkout_incomplete`.
- Treating a `processing` claim as `payment_failed`: the overlapping PostgreSQL complete returned 422 while the winner was still inside the plugin call.

## Watch out
- Unknown outcomes still stay `processing` with `outcome_unknown` and must return `provider_outcome_unknown` immediately, without waiting.

## In the code:
- `crates/domains/ecom-checkout/src/lib.rs`
- `crates/domains/ecom-payments/src/lib.rs`
