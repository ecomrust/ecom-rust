---
title: Tax quotes skip the provider only when no rate applies
author: JeenLabs
date: 2026-12-29
branch: cursor/taxes-and-totals-22fb
id: l-29e0a67c
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-catalog/src/lib.rs
  - crates/domains/ecom-pricing/Cargo.toml
  - crates/domains/ecom-pricing/src/discounts.rs
  - crates/domains/ecom-pricing/src/lib.rs
  - crates/domains/ecom-pricing/src/promotions.rs
  - crates/domains/ecom-pricing/src/sql.rs
  - crates/domains/ecom-pricing/tests/prices.rs
  - crates/ecom-api/src/assembly.rs
  - crates/ecom-api/src/surfaces/admin/catalog.rs
  - crates/ecom-db/src/dialect.rs
---

## Decided
- `PricingPort::taxes` returns no tax without calling `ecom.tax` when no configured rate matches the destination, because API tests and payment test doubles run without the tax guest and the internal provider taxes only configured rates.
- The caller passes the currency exponent in the tax request `context`, because the guest has no currency table and computes in integer minor units.
- Catalog writes share-lock the tax category before locking the product, so deleting a category, which locks the category and then clears products, cannot deadlock.
- Tax configuration writes serialize on the store's default category row.

## In the code:
- `crates/domains/ecom-pricing/src/tax.rs`
- `plugins/ecom.tax/src/lib.rs`
- `crates/domains/ecom-catalog/src/lib.rs`
