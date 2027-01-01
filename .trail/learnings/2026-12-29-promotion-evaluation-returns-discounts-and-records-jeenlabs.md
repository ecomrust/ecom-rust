---
title: Promotion evaluation returns discounts and records attachments until discount rows exist
author: JeenLabs
date: 2026-12-29
branch: cursor/prices-and-promotions-22fb
id: l-a01457f2
scope: repo
status: active
src: agent
touches:
  - crates/ecom-api/src/error.rs
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/openapi.rs
  - crates/ecom-api/src/surfaces/admin/pricing.rs
  - crates/ecom-api/tests/pricing.rs
  - crates/ecom-api/tests/routes.rs
---

## Decided
- `PricingPort::promotions` takes a separate `PromotionPurchase` because adding lines to `PurchaseView` would break every crate that builds one.
- It returns `PromotionDiscount`s and persists only `purchase_promotions`, because the discounts table does not exist yet.
- `PricingPort::consume` redeems promotions once per order under the promotion row lock, so concurrent checkouts cannot exceed a usage limit.
- Promotion writes lock the promotion row before its attachments, otherwise a concurrent delete can deadlock or leave an orphan.
- `replace_base_prices` updates in place and keeps an existing compare-at amount, because the product editor sends only the amount.
- Only the `/prices` routes answer with the `invalid_price` code, because product editor clients already expect `validation_error` with a `price` field.

## Watch out
- Updating a promotion's actions replaces them with new ids.
- The caller of `promotions` and `apply_code` must hold the purchase lock.
