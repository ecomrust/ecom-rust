---
title: Postgres order inserts must cast money and read bigint sequences
author: JeenLabs
date: 2026-12-28
branch: cursor/checkout-complete-22fb
id: l-6e622d3a
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-inventory/src/lib.rs
  - crates/domains/ecom-inventory/src/sql.rs
  - crates/domains/ecom-orders/Cargo.toml
  - crates/domains/ecom-orders/src/lib.rs
  - crates/domains/ecom-payments/Cargo.toml
  - crates/domains/ecom-payments/src/lib.rs
  - crates/ecom-api/Cargo.toml
  - crates/ecom-api/src/error.rs
---

## Decided
- Order and order-line money binds are `CAST(... AS numeric)` on PostgreSQL. Text binds fail with `column is of type numeric but expression is of type text`.
- `number_sequences.value` is `BIGINT`. The second order in a store must read that column as `i64` as well as `i32`.

## Tried and ruled out
- Reusing the SQLite integer money bind on PostgreSQL: the first complete failed before placement.

## In the code:
- `crates/domains/ecom-orders/src/lib.rs`
