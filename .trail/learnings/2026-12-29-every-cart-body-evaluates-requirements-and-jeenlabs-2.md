---
title: "Every cart body evaluates requirements, and only a started payment skips orderability"
author: JeenLabs
date: 2026-12-29
branch: cursor/purchase-details-api-22fb
id: l-04838ad7
scope: repo
status: active
replaces: l-8a39c8f8
src: agent
touches:
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/ecom-api/tests/purchase_gaps.rs
  - crates/ecom-app/tests/checkout_complete.rs
  - crates/domains/ecom-payments/src/lib.rs
---

## Decided
- `load_body` requires `Ports` and always evaluates requirements. Internal callers use `load_access`, because an optional-ports path let `POST /carts` return an empty cart that looked ready to confirm.
- `create_for_cart` and `has_payment_method` use the same active, storefront-visible methods the shopper sees.
- A joining complete skips `not_orderable` only when the draft's payment is in flight or has succeeded, in preflight and again under the cart lock. An unpaid leftover draft would otherwise take its first payment for a withdrawn product.

## Tried and ruled out
- Skipping whenever `draft_is_live` held: a fresh completion claim with a `checkout` payment also counts as live, and retrying it charged for an archived product.

## In the code:
- `crates/domains/ecom-checkout/src/lib.rs` `load_body`, `payment_started`, `complete`, `has_payment_method`
- `crates/domains/ecom-payments/src/lib.rs` `create_for_cart`
