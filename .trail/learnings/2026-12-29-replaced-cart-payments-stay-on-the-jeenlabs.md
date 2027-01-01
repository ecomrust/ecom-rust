---
title: Replaced cart payments stay on the cart and cancel voids payments before releasing stock
author: JeenLabs
date: 2026-12-29
branch: cursor/purchase-details-api-22fb
id: l-2d92ef51
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-orders/src/lib.rs
  - crates/domains/ecom-payments/src/lib.rs
  - crates/domains/ecom-payments/src/reads.rs
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/openapi.rs
  - crates/ecom-api/src/purchase.rs
  - crates/ecom-api/src/surfaces/admin/mod.rs
  - crates/ecom-api/src/surfaces/store/mod.rs
  - crates/ecom-api/tests/openapi.rs
---

## Decided
- `create_from_cart` moves only non-void payments onto a new draft. Superseded payments stay on the cart, so an order read can show the payment its cancellation voided without listing earlier attempts.
- Cancel voids pending payments after locking the order and before releasing stock, matching cart edits, which lock payments ahead of stock levels.
- Admin order readers include drafts that hold a processing payment, looked up once per list through `PaymentPort::processing_owners`. Store reads keep hiding every draft.
- Admin order bodies never inline payments; `/orders/{id}/payments` checks `read_payments`.

## In the code:
- `crates/domains/ecom-orders/src/lib.rs` `create_from_cart`, `cancel_order`, `admin_orders`
- `crates/domains/ecom-payments/src/reads.rs`
- `crates/ecom-api/src/purchase.rs` `order_detail`
