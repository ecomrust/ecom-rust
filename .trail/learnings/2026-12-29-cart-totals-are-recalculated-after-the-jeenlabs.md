---
title: Cart totals are recalculated after the edit commits
author: JeenLabs
date: 2026-12-29
branch: cursor/taxes-and-totals-22fb
id: l-59de63c6
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - crates/domains/ecom-checkout/src/delivery.rs
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-checkout/src/purchase.rs
  - crates/domains/ecom-checkout/src/sql.rs
  - crates/domains/ecom-fulfillment/src/fulfill.rs
  - crates/domains/ecom-fulfillment/src/lib.rs
  - crates/domains/ecom-orders/src/lib.rs
  - crates/domains/ecom-pricing/src/discounts.rs
  - crates/domains/ecom-pricing/src/lib.rs
---

## Decided
- Cart edits set `totals_stale` and bump `lock_version`; `refresh_delivery` then requotes delivery and recalculates totals, so every cart route, payment creation, and completion share one path.
- Recalculation stores discounts and fees, commits, quotes tax with no transaction open, and stores tax only if `lock_version` is unchanged.
- The cart keeps its own discount, fee, and tax rows while a draft holds copies, so rolling back a draft only deletes the copies.
- `release_purchase` frees promotion usage without locking promotions and keeps the rows, so a canceled order still shows its totals.
- The store surcharge lives in `order_surcharges`, owned by pricing, and is edited through admin `/store`.

## In the code:
- `crates/domains/ecom-checkout/src/totals.rs`
- `crates/domains/ecom-checkout/src/delivery.rs`
- `crates/domains/ecom-pricing/src/totals.rs`
- `crates/domains/ecom-pricing/src/discounts.rs`
