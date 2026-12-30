---
title: Digital delivery is its own fulfillment beside shipping
author: JeenLabs
date: 2026-12-29
branch: cursor/digital-goods-and-pickup-22fb
id: l-5af4a956
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - crates/domains/ecom-catalog/src/lib.rs
  - crates/domains/ecom-checkout/src/delivery.rs
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-fulfillment/Cargo.toml
  - crates/domains/ecom-fulfillment/src/config.rs
  - crates/domains/ecom-fulfillment/src/fulfill.rs
  - crates/domains/ecom-fulfillment/src/lib.rs
  - crates/domains/ecom-fulfillment/src/quoting.rs
  - crates/domains/ecom-orders/src/lib.rs
---

## Decided
- Digital lines get a separate, automatically selected delivery rate and fulfillment, so a mixed order still ships its physical items through the usual records.
- `FulfillmentPort::requirements` now reports `ship_address_required` and `delivery_method_required`, so checkout no longer assumes every cart ships.
- One download link covers a line and an asset, and its click limit scales with the quantity bought, because one row per unit could create a million rows.
- Download tokens are recomputed from `Ports::token_pepper` and a stored nonce, so jobs and the API show the same link without storing a bearer secret.
- Digital fulfillment uses the same paid check as shipping, so the default offline method still delivers downloads.

## In the code:
- `crates/domains/ecom-fulfillment/src/digital.rs`
- `crates/domains/ecom-fulfillment/src/quoting.rs`
- `crates/domains/ecom-checkout/src/delivery.rs`
