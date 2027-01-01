---
title: Catalog prices resolve on the caller transaction and lowering an archived line still works
author: Cursor
date: 2027-01-01
branch: cursor/catalog-price-resolution-22fb
id: l-e542be43
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-catalog/src/browse.rs
  - crates/domains/ecom-catalog/src/lib.rs
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-checkout/src/purchase.rs
  - crates/domains/ecom-pricing/src/lib.rs
  - crates/ecom-api/src/error.rs
  - crates/ecom-api/src/surfaces/admin/catalog.rs
  - crates/ecom-api/src/surfaces/store/mod.rs
  - crates/ecom-api/tests/commerce_providers.rs
  - crates/ecom-kernel/src/plugins.rs
---

## Decided
- Resolve a buyer's catalog inside pricing from a company assignment, walking company ancestors, or from the customer's groups. CatalogPort is still absent, so pricing reads the catalog tables on the caller's transaction.
- `PricingPort::resolved_prices` takes that transaction because Admin and Store product reads already hold one. Opening a second read would miss uncommitted catalog rows and skip the held-transaction path.
- Take the highest priced list rung with `min_quantity` at most the quantity. A product outside a non-empty catalog assortment is not sold. An empty assortment does not restrict.
- Refuse a quantity below the catalog quantity rule with `quantity_below_catalog_rule`.
- When no catalog applies, keep the base price.

## Tried and ruled out
- Repricing a cart line by requiring the variant to stay orderable after every quantity change: lowering an archived line then failed with `not_orderable`. Reprice only when the variant is still orderable, and keep the raise check.

## In the code
- `crates/domains/ecom-pricing/src/catalog.rs`
- `crates/domains/ecom-checkout/src/purchase.rs` `update_item`
- `crates/ecom-kernel/src/ports.rs` `PriceRequest`
