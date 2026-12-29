---
title: Lowering or removing a cart line holds only the stock that is free
author: JeenLabs
date: 2026-12-29
branch: cursor/purchase-details-api-22fb
id: l-91ade1b6
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-checkout/src/sql.rs
  - crates/domains/ecom-inventory/src/lib.rs
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/middleware.rs
  - crates/ecom-api/src/openapi.rs
  - crates/ecom-api/src/surfaces/store/mod.rs
  - crates/ecom-app/tests/checkout_complete.rs
  - crates/ecom-kernel/src/ports.rs
---

## Decided
- Lowering or removing a cart line resyncs holds through `InventoryPort::reserve_available`, which runs the same variant-ordered pass as `reserve` but holds only what is free. A shopper must be able to reduce a line that is already over stock, and the strict pass would refuse that edit.
- Raising a quantity keeps the strict `reserve`, so raising never oversells.
- `stock_short` credits the cart's live hold and expired holds in a single statement, because two `datetime('now')` reads on SQLite could straddle a second.

## In the code:
- `crates/domains/ecom-inventory/src/lib.rs` `reserve`
- `crates/domains/ecom-checkout/src/purchase.rs` `update_item`
- `crates/domains/ecom-checkout/src/lib.rs` `stock_short`
