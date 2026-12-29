---
title: Customer metrics are recomputed from order events
author: JeenLabs
date: 2026-12-29
branch: cursor/customer-accounts-22fb
id: l-9378d03f
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-customers/src/lib.rs
  - crates/domains/ecom-identity/src/customer.rs
  - crates/domains/ecom-orders/src/lib.rs
  - crates/domains/ecom-platform/tests/notify.rs
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/openapi.rs
  - crates/ecom-api/src/surfaces/admin/mod.rs
  - crates/ecom-api/src/surfaces/store/account.rs
  - crates/ecom-api/tests/customers.rs
---

## Decided
- `customers.refresh_metrics` subscribes to `order.placed` and `order.canceled` and recomputes the customer's order count, spend, and last order time. Recomputing keeps replays harmless and keeps the customer lock out of checkout.
- Deleting a customer detaches their carts before locking the customer, and associating a cart locks the customer after the cart, so a deleted customer leaves no cart behind.
- Saved addresses are edited in place because carts and orders only hold ownerless snapshots.

## In the code:
- `crates/domains/ecom-customers/src/lib.rs` `refresh_metrics`, `delete`
- `crates/domains/ecom-checkout/src/lib.rs` `detach_customer`, `associate`
