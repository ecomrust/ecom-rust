---
title: Unsent payment claims can be reclaimed and refund retries are bounded
author: JeenLabs
date: 2026-12-29
branch: cursor/payment-lifecycle-22fb
id: l-34894cee
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-orders/src/lib.rs
  - crates/domains/ecom-payments/Cargo.toml
  - crates/domains/ecom-payments/src/lib.rs
  - crates/domains/ecom-payments/src/lifecycle.rs
  - crates/domains/ecom-payments/src/operations.rs
  - crates/domains/ecom-payments/src/reads.rs
  - crates/domains/ecom-payments/tests/lifecycle.rs
  - crates/ecom-api/src/purchase.rs
  - crates/ecom-api/src/surfaces/store/mod.rs
  - crates/ecom-app/tests/checkout_complete.rs
---

## Decided
- A capture or void claim still unsent after a minute is restored to its previous status whenever its order is locked for a payment change or cancellation. Restoring clears `operation_id`, so a runner that resumes later cannot send it.
- A payment restored to `failed` gets `operation = capture` back, because it still holds the authorization the capture failed on. Cancellation settlement voids those payments too.
- Refunds the provider certainly did not take (`plugin_unavailable`, `unavailable`, `rate_limited`) are requeued with the same refund id and fail after five attempts.
- `orders.payment_status` is derived from payments at placement and cancellation. Fulfillment eligibility reads live payments and non-failed refunds.
## Watch out
- `payments.execute_refunds` is queued one minute ahead so the reserving caller runs first. Tests that drive it must move `outbox_events.available_at` back.
## In the code:
- `crates/domains/ecom-payments/src/lifecycle.rs` `release_unsent`, `restored_operation`, `execute_refund`, `queue_refunds`
- `crates/domains/ecom-orders/src/lib.rs` `unpaid`, `refresh_payment_status`, `shopper_cancel_order`
