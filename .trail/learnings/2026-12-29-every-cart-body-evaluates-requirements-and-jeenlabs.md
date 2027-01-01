---
title: "Every cart body evaluates requirements, and overlapping completions join a live draft"
author: JeenLabs
date: 2026-12-29
branch: cursor/purchase-details-api-22fb
id: l-8a39c8f8
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-checkout/src/purchase.rs
  - crates/domains/ecom-payments/src/lib.rs
  - crates/ecom-api/src/surfaces/store/mod.rs
  - crates/ecom-api/tests/purchase_gaps.rs
  - crates/ecom-app/tests/checkout_complete.rs
---

## Decided
- `load_body` requires `Ports` and always evaluates requirements. Internal callers use `load_access`, because an optional-ports path let `POST /carts` return an empty cart that looked ready to confirm.
- `create_for_cart` picks from the same `storefront_methods` list the shopper sees, so a hidden method cannot be used.
- When another complete holds a live draft, a joining complete ignores `not_orderable`: that draft's orderability was decided when it was prepared, and refusing would contradict the order being placed.

## In the code:
- `crates/domains/ecom-checkout/src/lib.rs` `load_body`, `complete`
- `crates/domains/ecom-payments/src/lib.rs` `create_for_cart`
