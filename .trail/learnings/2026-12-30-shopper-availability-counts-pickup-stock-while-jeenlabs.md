---
title: Shopper availability counts pickup stock while staff counts stay on the default location
author: JeenLabs
date: 2026-12-30
branch: cursor/digital-goods-and-pickup-22fb
id: l-f40ae179
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-inventory/src/lib.rs
  - crates/domains/ecom-catalog/src/lib.rs
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/ecom-api/src/surfaces/admin/catalog.rs
---

## Decided
- `StockCount::shopper_available` is the best single count among the default location and locations offered by an open pickup method, so pickup-only stock can be sold. `on_hand` and `available` stay on the default location, because the product editor edits that location.
- A cart with neither an address nor a pickup location may hold pickup-only stock with a lenient reservation. Once a destination is chosen, reservation and completion use that location.

## In the code:
- `crates/domains/ecom-inventory/src/lib.rs`
- `crates/domains/ecom-checkout/src/lib.rs`
