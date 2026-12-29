---
title: "Capture, void, and refund claim in the caller's transaction and run after commit"
author: JeenLabs
date: 2026-12-29
branch: cursor/payment-lifecycle-22fb
id: l-bd1a1381
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-payments/src/lifecycle.rs
  - crates/ecom-api/src/error.rs
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/openapi.rs
  - crates/ecom-api/src/purchase.rs
  - crates/ecom-api/src/surfaces/admin/inventory.rs
  - crates/ecom-api/src/surfaces/admin/mod.rs
  - crates/ecom-api/tests/routes.rs
  - crates/ecom-app/tests/checkout_complete.rs
---

## Decided
- Capture and void are split into `claim_capture`/`claim_void` on a caller's `Tx` and `Payments::run` after that `Tx` commits. The admin routes mark their idempotency claim committed in the same transaction as the payment claim, and no provider call happens while a transaction is open.
- Refunds use the same split through `PaymentPort::reserve_refunds` and `execute_refunds`. Reserving also enqueues `payments.execute_refunds`; `submitted_at` makes the second runner a no-op.
- Every lifecycle write locks the order row before its payments.
- Order cancellation voids offline payments in its own transaction, which existing cancel responses rely on. Other providers stay pending until the queued `orders.settle_cancellation` job voids them at the provider.
- Capture, void, and refund call `Plugins::invoke_provider`, because the legacy `invoke_payment_provider` only builds authorize and charge requests.
## Watch out
- `payment_status` is recomputed by `OrderPort::refresh_payment_status` after each lifecycle change.
## In the code:
- `crates/domains/ecom-payments/src/lifecycle.rs`
- `crates/ecom-api/src/surfaces/admin/payments.rs`
- `crates/domains/ecom-orders/src/lib.rs` `cancel_order`
- `crates/ecom-app/src/lib.rs` `job_handlers`
