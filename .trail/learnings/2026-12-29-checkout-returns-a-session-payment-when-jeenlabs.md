---
title: Checkout returns a session payment when its draft runs out of stock
author: JeenLabs
date: 2026-12-29
branch: cursor/stripe-plugin-22fb
id: l-4d167cb3
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-payments/src/lib.rs
  - crates/domains/ecom-payments/src/lifecycle.rs
  - crates/domains/ecom-payments/src/sessions.rs
  - crates/domains/ecom-payments/src/webhooks.rs
  - crates/ecom-api/src/surfaces/store/mod.rs
  - crates/ecom-api/src/surfaces/store/sessions.rs
  - crates/ecom-api/tests/hosted/mod.rs
  - crates/ecom-api/tests/sessions.rs
  - crates/ecom-api/tests/webhooks_in.rs
---

## Decided
- `finish_order` handles a failed allocation itself, so both the shopper's completion and the webhook job return the money. It rolls back the failed transaction, then under the cart and order locks unapplies the draft's session payment and discards the draft with checkout's own `rollback_draft`.
- Providers can report a delayed payment through the `processing` session action, which extends the session like a browser completion does.
- An unapplied refund row is recorded before the provider is called, so an early refund event settles it.
- The plain cart payment route decides whether a cart is free inside the locked transaction, after delivery was refreshed.
## In the code:
- `crates/domains/ecom-checkout/src/lib.rs` `release_unfillable_draft`
- `crates/domains/ecom-payments/src/sessions.rs` `unapply_draft`, `return_unapplied`
- `crates/ecom-api/src/surfaces/store/sessions.rs` `check_method`
