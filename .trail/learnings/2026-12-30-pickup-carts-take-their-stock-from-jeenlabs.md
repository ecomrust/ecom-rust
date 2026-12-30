---
title: Pickup carts take their stock from the chosen pickup location
author: JeenLabs
date: 2026-12-30
branch: cursor/digital-goods-and-pickup-22fb
id: l-92134801
scope: repo
status: active
src: agent
touches:
  - README.md
  - crates/domains/ecom-checkout/src/delivery.rs
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-checkout/src/purchase.rs
  - crates/domains/ecom-checkout/src/totals.rs
  - crates/domains/ecom-fulfillment/src/config.rs
  - crates/domains/ecom-fulfillment/src/fulfill.rs
  - crates/domains/ecom-fulfillment/src/lib.rs
  - crates/domains/ecom-fulfillment/src/quoting.rs
  - crates/ecom-api/src/lib.rs
---

## Decided
- A cart's `preferred_stock_location_id` switches it to pickup. Checkout reserves and allocates through `FulfillmentPort::stock_lines`, so the units come from the location the shopper collects from.
- Pickup rates use the calculator amount directly, because the shipping provider prices a destination address that pickup does not have.
- Choosing a shipping method or clearing the location leaves pickup, so a cart cannot stay half in each mode.

## In the code:
- `crates/domains/ecom-fulfillment/src/pickup.rs`
- `crates/domains/ecom-fulfillment/src/quoting.rs`
- `crates/domains/ecom-checkout/src/lib.rs`
