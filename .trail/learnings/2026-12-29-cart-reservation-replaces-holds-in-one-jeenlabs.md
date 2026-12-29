---
title: Cart reservation replaces holds in one variant-ordered pass
author: JeenLabs
date: 2026-12-29
branch: cursor/checkout-complete-22fb
id: l-16fb5951
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-inventory/src/lib.rs
  - crates/domains/ecom-orders/src/lib.rs
  - crates/domains/ecom-payments/src/lib.rs
  - crates/ecom-api/src/middleware.rs
  - crates/ecom-api/src/surfaces/admin/mod.rs
  - crates/ecom-app/tests/checkout_complete.rs
  - crates/ecom-kernel/src/ports.rs
---

## Decided
- `InventoryPort::reserve` replaces all of a cart's holds in one pass. It locks the union of held and wanted stock levels in ascending variant order before changing holds, so `reserve_cart` no longer calls `release` first. A separate release could lock a higher level before reserve asked for a lower one.
- Locking a stock level deletes that level's expired cart holds and removes them from `reserved_count`. Callers re-read their own hold after taking the lock, or an expired hold is subtracted twice. Availability reads that do not lock add expired cart holds back, and `held_by_cart` counts only live holds so the cart's own expired hold is not credited twice.
- Mutating API requests run their handler and idempotency response storage in a detached task, keyed or not, because an unkeyed completion must also survive a dropped connection.
- Completion records each payment's attempt and whether it had already failed during preflight. Under the cart lock a failure that happened since then returns `payment_failed`. Comparing attempts alone misses a request that started while the attempt was still processing.
- Order numbers come from one upsert on `number_sequences`, because `FOR UPDATE` locks nothing before the first row exists.

## Watch out
- Stock allocation and deallocation take the same variant order. Any new code locking several stock levels in one transaction must do so too.
- Aborting an HTTP completion no longer stops it. Tests that simulate a crashed completion drop the `ecom_checkout::complete` future directly.
- Optional UUID binds on PostgreSQL must use `Value::String(None)` to match `uuid_val`; a pooled prepared statement rejects a mixed type.

## In the code:
- `crates/domains/ecom-inventory/src/lib.rs`
- `crates/domains/ecom-checkout/src/lib.rs`
- `crates/domains/ecom-orders/src/lib.rs`
- `crates/ecom-api/src/middleware.rs`
- `crates/ecom-app/tests/checkout_complete.rs`
