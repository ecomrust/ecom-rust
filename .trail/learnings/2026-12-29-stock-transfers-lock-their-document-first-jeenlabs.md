---
title: Stock transfers lock their document first and recount rebuilds only held and incoming counters
author: JeenLabs
date: 2026-12-29
branch: cursor/stock-transfers-22fb
id: l-622de3ef
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - crates/domains/ecom-inventory/Cargo.toml
  - crates/domains/ecom-inventory/src/lib.rs
  - crates/domains/ecom-inventory/tests/ledger.rs
  - crates/ecom-app/Cargo.toml
  - crates/ecom-app/src/lib.rs
  - crates/ecom-app/tests/jobs.rs
  - crates/domains/ecom-inventory/src/transfers.rs
  - crates/domains/ecom-inventory/src/admin.rs
  - crates/ecom-api/src/surfaces/admin/inventory.rs
---

## Decided
- Every transfer write locks the `stock_transfers` row, then takes the shared location advisory lock, then locks stock levels in the usual order. Concurrent transitions therefore see the new status and fail with `invalid_transition`.
- Recount rebuilds only `reserved_count` from cart holds and `incoming_count` from transfers in flight. On-hand and allocated counters are left alone because stock and allocations from before the ledger have no movements.
- Admin inventory routes report `insufficient_stock` under that name, while checkout keeps reporting `out_of_stock`.
- Cart holds take their lifetime from the store's `reservation_hold_minutes` setting when written, so the expiry sweep only compares `expires_at`.
- A receipt response carries the updated transfer under `stock_transfer`, so a client needs one call to refresh both.

## Watch out
- Withdrawing incoming units clamps at zero, since a destination level recreated during transit never counted them.

## In the code:
- `crates/domains/ecom-inventory/src/transfers.rs`
- `crates/domains/ecom-inventory/src/admin.rs` `recount`, `release_reservation`
- `crates/domains/ecom-inventory/src/lib.rs` `expire_reservations`, `hold_minutes`
- `crates/ecom-api/src/surfaces/admin/inventory.rs` `fail`
