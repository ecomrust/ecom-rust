---
title: Catalog activation also activates the owned price list
author: Cursor
date: 2027-01-01
branch: cursor/b2b-admin-apis-22fb
id: l-30ce636e
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - crates/domains/ecom-customers/src/lib.rs
  - crates/domains/ecom-pricing/src/lib.rs
  - crates/domains/ecom-pricing/tests/prices.rs
  - crates/domains/ecom-stores/Cargo.toml
  - crates/domains/ecom-stores/src/lib.rs
  - crates/domains/ecom-stores/src/sql.rs
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/openapi.rs
  - crates/ecom-api/src/surfaces/admin/mod.rs
---

## Decided
- Creating a catalog also creates its owned price list. Activating or deactivating the catalog writes the same status onto that list, because price resolution only reads a catalog-owned list whose status is `active` or `scheduled`.
- `POST /prices/bulk_upsert` accepts `price_list_id` and `min_quantity`. A missing list id still writes a base price with `price_list_id` null and `min_quantity` 1. The same variant may repeat on a list when the quantity breaks differ.
- A catalog assignment request names exactly one customer group or one company. Sending both ids is refused.
- Dashboard matching treats `products/catalogs`, `products/price-lists`, and `products/price_lists` as static segments before `products/:id`. `customers/groups` is matched before `customers/:id`.

## Tried and ruled out
- Leaving catalog activation separate from the owned list: a catalog marked active would still sell the base price.

## Watch out
- Customers have no `deleted_at`. Membership checks look up `customers` by id only.

In the code:
- `crates/ecom-api/src/surfaces/admin/b2b.rs` `catalogs_create`, `catalogs_assign`
- `crates/domains/ecom-stores/src/catalogs.rs` `set_status`
- `crates/domains/ecom-pricing/src/lib.rs` `bulk_upsert`
- `ui/ecom-dashboard-core/src/routes.rs` `match_path`
