---
title: Order cancel locks the order first and releases only its recorded allocation
author: JeenLabs
date: 2026-12-29
branch: cursor/checkout-complete-22fb
id: l-53d2f532
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-inventory/src/lib.rs
  - crates/domains/ecom-orders/src/lib.rs
  - crates/ecom-app/tests/checkout_complete.rs
---

## Decided
- Cancel takes the order row lock before it checks status or touches stock, matching finalize, which locks the cart, then the order, then stock levels. On PostgreSQL this is `FOR UPDATE`; on SQLite it is a no-op write to the order row, which takes the database write lock.
- Deallocate releases only the quantity recorded on that order's `stock_reservations` rows and deletes those rows, so a repeated release changes nothing and cannot consume another order's allocation.
- Deallocate locks each stock level before re-reading and deleting the order's allocation rows on it, the same order allocate uses.
- Allocate and deallocate both lock stock levels sorted by variant id, so a multi-line cancel and a multi-line complete of another order cannot lock the same levels in opposite orders.
## Tried and ruled out
- Reading the order status without a lock: on PostgreSQL several concurrent cancels all saw `placed` and each returned 200.
- Releasing the line item quantities on every deallocate: a second call subtracted the same units again from `allocated_count`.
- Deleting the allocation rows with `RETURNING` before locking the level: that locks reservation rows ahead of stock levels, reversing allocate's order.
## Watch out
- Cancel skips the cart lock because it never writes the cart. Any cancel step that writes the cart must lock the cart before the order.
- Order allocation rows carry an `expires_at`. An expiry sweep must spare rows with an `order_id`, or cancel will release nothing.
## In the code:
- `crates/domains/ecom-orders/src/lib.rs`: `cancel_order`, `complete_order`, `lock_status`
- `crates/domains/ecom-inventory/src/lib.rs`: `allocate`, `deallocate_order`, `lock_level_id`
- `crates/ecom-app/tests/checkout_complete.rs`: `concurrent_cancels_release_an_orders_stock_once`
