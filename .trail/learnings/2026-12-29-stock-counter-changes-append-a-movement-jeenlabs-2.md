---
title: Stock counter changes append a movement and availability follows the default location
author: JeenLabs
date: 2026-12-29
branch: cursor/inventory-ledger-22fb
id: l-f5bdd91c
scope: repo
status: active
replaces: l-6f4fd74e
src: agent
touches:
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-inventory/src/admin.rs
  - crates/domains/ecom-inventory/src/lib.rs
  - crates/domains/ecom-inventory/tests/ledger.rs
  - crates/ecom-api/src/error.rs
  - crates/ecom-api/src/surfaces/admin/inventory.rs
  - crates/ecom-api/tests/inventory.rs
  - crates/ecom-app/tests/checkout_complete.rs
  - crates/domains/ecom-inventory/src/ledger.rs
  - crates/ecom-db/src/migrations/m20261229_000030_stock_ledger.rs
---

## Decided
- Every change to `count_on_hand`, `allocated_count`, or `reserved_count` inserts a `stock_movements` row in the same transaction. Cart holds use the `reserved` and `unreserved` kinds so `allocated` and `released` still describe only `allocated_count`.
- Replacing a cart's holds records each level's net reserved change, so repeating the same reservation adds no movement.
- Allocation releases all of the cart's holds before allocating, because the default location or a variant's tracking can change during checkout.
- Order allocation rows in `stock_reservations` stay the source of what an order already allocated, because orders placed before the ledger have no movements.
- Availability reads count only the default location's level, since reserve and allocate take stock there. The default location must stay active.
- Every writer of several stock levels locks by ascending `(variant_id, level_id)`.
- Append-only triggers guard the ledger, since each migrate grants the app role write access again.
- Inventory write routes mark their idempotency claim committed inside the write transaction.

## Tried and ruled out
- Locking the default location's level before a variant's other levels: release locked by id, so the two orders could deadlock.

## Watch out
- Tests that count rows by touching `updated_at` fail on `stock_movements`.
- The default stock location cannot be deleted or demoted directly; make another active location the default instead.
- Bulk upserts take the shared form of the store's location advisory lock.

## In the code:
- `crates/domains/ecom-inventory/src/ledger.rs`
- `crates/domains/ecom-inventory/src/lib.rs`
- `crates/domains/ecom-inventory/src/admin.rs`
- `crates/domains/ecom-checkout/src/lib.rs`
- `crates/ecom-api/src/surfaces/admin/inventory.rs`
- `crates/ecom-db/src/migrations/m20261229_000030_stock_ledger.rs`
