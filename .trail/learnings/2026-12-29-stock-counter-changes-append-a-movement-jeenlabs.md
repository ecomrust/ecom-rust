---
title: Stock counter changes append a movement in the same transaction
author: JeenLabs
date: 2026-12-29
branch: cursor/inventory-ledger-22fb
id: l-6f4fd74e
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-checkout/src/purchase.rs
  - crates/domains/ecom-inventory/Cargo.toml
  - crates/domains/ecom-inventory/src/lib.rs
  - crates/domains/ecom-inventory/src/sql.rs
  - crates/ecom-api/src/error.rs
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/openapi.rs
  - crates/ecom-api/src/surfaces/admin/mod.rs
---

## Decided
- Every change to `count_on_hand`, `allocated_count`, or `reserved_count` inserts a `stock_movements` row in the same transaction. Cart holds use the `reserved` and `unreserved` kinds so `allocated` and `released` still describe only `allocated_count`.
- Replacing a cart's holds records each level's net reserved change, so repeating the same reservation adds no movement.
- Order allocation rows in `stock_reservations` stay the source of what an order already allocated, because orders placed before the ledger have no movements.
- Append-only triggers guard the ledger, since each migrate grants the app role write access again.
- Multi-level writers lock by ascending variant, then the default location's level, then other levels by id.

## Watch out
- Tests that count rows by touching `updated_at` fail on `stock_movements`.
- The default stock location cannot be deleted or demoted directly; make another location the default instead.

## In the code:
- `crates/domains/ecom-inventory/src/ledger.rs`
- `crates/domains/ecom-inventory/src/lib.rs`
- `crates/ecom-db/src/migrations/m20261229_000030_stock_ledger.rs`
