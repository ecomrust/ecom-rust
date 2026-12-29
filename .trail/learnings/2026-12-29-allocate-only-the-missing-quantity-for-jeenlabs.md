---
title: Allocate only the missing quantity for each order
author: JeenLabs
date: 2026-12-29
branch: cursor/checkout-complete-22fb
id: l-bba8a77a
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
- Finalize returns the existing order when it is already placed or canceled, before calling allocate. SQLite `lock_cart` is a plain SELECT, so finalize also write-locks the order row.
- The first slice has no movement ledger. Allocate records the quantity already taken for that order on `stock_reservations.order_id` and adds only the missing quantity. A second allocate of the same order adds zero.
- SQLite `lock_level` touches the stock row before reading counts, because a SELECT does not serialize writers.
- Cancel deletes those order allocation rows when it releases allocated stock.

## Tried and ruled out
- Always adding `item.quantity` in allocate: two overlapping completes of one SQLite cart both returned 200 and `allocated_count` became 2.
- Relying on `lock_cart` to serialize SQLite finalize: the SQLite statement is a plain SELECT.

## Watch out
- Order allocation rows are not live cart holds. `reserved_count` is released during allocate. Cancel must delete the order rows so a later allocate of a new order is not treated as already done.

## In the code:
- `crates/domains/ecom-checkout/src/lib.rs`
- `crates/domains/ecom-inventory/src/lib.rs`
