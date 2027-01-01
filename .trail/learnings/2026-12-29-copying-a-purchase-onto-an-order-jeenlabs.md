---
title: Copying a purchase onto an order reserves promotion usage before payment
author: JeenLabs
date: 2026-12-29
branch: cursor/prices-and-promotions-22fb
id: l-b1accb34
scope: repo
status: active
replaces: l-a01457f2
src: agent
touches:
  - crates/domains/ecom-catalog/src/lib.rs
  - crates/domains/ecom-pricing/src/discounts.rs
  - crates/domains/ecom-pricing/src/lib.rs
  - crates/domains/ecom-pricing/src/promotions.rs
  - crates/domains/ecom-pricing/tests/prices.rs
  - crates/ecom-api/src/surfaces/admin/catalog.rs
  - crates/ecom-api/src/surfaces/admin/pricing.rs
  - crates/ecom-api/tests/pricing.rs
  - crates/ecom-kernel/src/ports.rs
  - crates/ecom-types/src/money.rs
---

## Decided
- `PricingPort::promotions` takes a separate `PromotionPurchase` because adding lines to `PurchaseView` would break every crate that builds one.
- It returns `PromotionDiscount`s and persists only `purchase_promotions`, because the discounts table does not exist yet.
- `copy_purchase` reserves redemptions under the usage limit, because checkout takes payment between creating the draft and placing it. `consume` then marks them consumed.
- Every promotion write locks promotion rows in ascending id order before attachments or redemptions, otherwise concurrent carts can deadlock.
- Evaluation and code changes share-lock the same candidate set, so carts do not queue behind one store-wide promotion and evaluation can follow `apply_code` in one transaction.
- `replace_base_prices` keeps the stored compare-at inside the upsert, because a separate read could overwrite a concurrent change.
- `list_prices` skips prices of deleted variants, because variants deleted earlier left their prices behind.
- `Money::allocate` uses exact wide integers, because minor units times a large weight overflowed `Decimal`.
- Only the `/prices` routes answer with the `invalid_price` code, because product editor clients already expect `validation_error` with a `price` field.

## Watch out
- Do not call `copy_purchase`, `consume`, or `release_purchase` after `promotions` or `apply_code` in the same transaction, because upgrading shared locks can deadlock.
- Updating a promotion's actions replaces them with new ids.
- The caller of the promotion methods must hold the purchase lock.
