---
title: Expanded carts keep defaults so foundation inserts still work
author: JeenLabs
date: 2026-12-28
branch: cursor/commerce-schema-22fb
id: l-824a331d
scope: repo
status: active
src: agent
touches:
  - crates/ecom-db/src/entities/addresses.rs
  - crates/ecom-db/src/entities/carts.rs
  - crates/ecom-db/src/entities/customer_credentials.rs
  - crates/ecom-db/src/entities/customer_sessions.rs
  - crates/ecom-db/src/entities/customers.rs
  - crates/ecom-db/src/entities/delivery_methods.rs
  - crates/ecom-db/src/entities/line_items.rs
  - crates/ecom-db/src/entities/mod.rs
  - crates/ecom-db/src/entities/number_sequences.rs
  - crates/ecom-db/src/entities/orders.rs
---

## Decided
- Add purchase columns to `carts` in a new migration with defaults (`currency` `USD`, `locale` `en`, zero totals, 16 zero `token_nonce` bytes). Foundation cart create still inserts only `channel_id`, `market_id`, and `token_hash`.
- Rebuild `carts` on SQLite because adding the completion CHECK needs a new table. Backfill existing rows, then restore unique `(store_id, token_hash)`.

## Tried and ruled out
- Requiring the new cart columns on insert: that would break the current Store cart-create SQL before checkout owns that handler.

## In the code:
- `crates/ecom-db/src/migrations/m20261228_000011_commerce_purchase.rs`
- `crates/ecom-api/src/surfaces/store/mod.rs`
- `crates/ecom-db/tests/isolation.rs`
