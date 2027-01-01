---
title: Catalog writes lock the product and SKU before changing variants
author: JeenLabs
date: 2026-12-29
branch: cursor/catalog-editing-api-22fb
id: l-6cda9493
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-catalog/src/lib.rs
  - crates/domains/ecom-catalog/src/sql.rs
  - crates/domains/ecom-inventory/src/lib.rs
  - crates/domains/ecom-pricing/src/lib.rs
  - crates/ecom-api/src/error.rs
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/openapi.rs
  - crates/ecom-api/src/routing.rs
  - crates/ecom-api/src/surfaces/admin/catalog.rs
  - crates/ecom-api/tests/routes.rs
---

## Decided
- Every catalog write on a product locks the product row before reading, and on SQLite takes the write lock with a no-op write, so edits and deletes of one product serialize.
- SKU checks take a PostgreSQL advisory lock keyed by store and lowercased SKU, because `variants.sku` has no unique index and two products could otherwise claim the same SKU.
- Lock order is product, SKU advisory lock, option types in id order, then the stock level.
- Availability for catalog reads comes from `InventoryPort::stock` on the caller transaction, which shares the inventory availability calculation including expired cart holds.

## In the code:
- `crates/domains/ecom-catalog/src/lib.rs` `lock_product`, `sku_taken`, `attach_options`
- `crates/domains/ecom-inventory/src/lib.rs` `stock_counts`
