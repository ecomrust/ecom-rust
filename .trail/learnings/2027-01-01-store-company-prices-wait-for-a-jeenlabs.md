---
title: Store company prices wait for a membership the caller can prove
author: JeenLabs
date: 2027-01-01
branch: cursor/catalog-price-resolution-22fb
id: l-8e13efb2
scope: repo
status: active
replaces: l-e542be43
src: agent
touches:
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-pricing/src/catalog.rs
  - crates/ecom-api/src/surfaces/store/mod.rs
  - crates/ecom-api/tests/catalog_prices.rs
---

## Decided
- A Store product read does not take `company_id` from the query until the caller can prove that company. Membership is not stored yet, so a Store `company_id` is refused. Admin reads may still pass `company_id`. Cart pricing still uses `carts.company_id`.
- Company catalog groups stay separate. Pricing walks them nearest first and uses a later group only when the nearer group does not price the variant. Within one group the cheapest list price wins.
- Checkout evaluation maps a `quantity_allowed` `not_orderable` error to `not_orderable`, a failed quantity rule to `quantity_below_catalog_rule`, and returns any other error.
- Store product filters use the same buyer as the product list, so `total_count` follows the catalog assortment.

## Tried and ruled out
- Flattening ancestor catalog groups and keeping the cheapest price across all of them: a parent catalog at `5.00` replaced the child catalog at `9.00`.
- Treating every `quantity_allowed` error as a quantity-rule failure: a product outside the assortment was reported as `quantity_below_catalog_rule`.

## In the code
- `crates/ecom-api/src/surfaces/store/mod.rs` `store_buyer`, `products_filters`
- `crates/domains/ecom-pricing/src/catalog.rs` `resolve_catalog_groups`, `list_price`
- `crates/domains/ecom-checkout/src/lib.rs` `evaluate`
