---
title: Delivery quotes run after cart edits commit and fall back to calculator amounts
author: JeenLabs
date: 2026-12-29
branch: cursor/delivery-rates-22fb
id: l-c3f339e1
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-checkout/src/delivery.rs
  - crates/domains/ecom-fulfillment/src/config.rs
  - crates/ecom-api/src/error.rs
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/middleware.rs
  - crates/ecom-api/src/openapi.rs
  - crates/ecom-api/src/purchase.rs
  - crates/ecom-api/src/routing.rs
  - crates/ecom-api/src/surfaces/admin/mod.rs
  - crates/ecom-api/src/surfaces/store/mod.rs
---

## Decided
- Cart edits clear `carts.delivery_quote_fingerprint` and commit; `refresh_delivery` then quotes with no transaction open and applies the plan under the cart lock. The shipping provider must never run inside a transaction.
- When no delivery rate provider is installed or the call fails, the quote uses the calculator amount computed in core. API tests and payment test doubles run without the shipping guest, and the internal provider only echoes that amount.
- Quotes never pick a rate on their own. Shoppers choose one, and a cart without a choice keeps `delivery_method_required`.
- `delivery_rates` rows carry `cart_id` or `order_id` and a stable `fulfillment_id`, because fulfillment records do not exist yet. Requotes keep the fulfillment and rate ids so an open choice stays valid.
- The unfiltered store delivery method list leaves out the seeded digital method, so existing storefronts do not offer it.

## Watch out
- A null `delivery_profile_id` means the shipping profile and an empty `calculator_config` costs nothing, which keeps the seeded Standard method working.

## In the code:
- `crates/domains/ecom-checkout/src/delivery.rs`
- `crates/domains/ecom-fulfillment/src/quoting.rs`
- `crates/domains/ecom-fulfillment/src/config.rs`
- `crates/ecom-db/src/migrations/m20261229_000035_delivery_rates.rs`
- `plugins/ecom.shipping/src/lib.rs`
