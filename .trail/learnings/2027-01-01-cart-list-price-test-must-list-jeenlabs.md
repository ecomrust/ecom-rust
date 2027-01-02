---
title: Cart list price test must list carts before reading one cart
author: JeenLabs
date: 2027-01-01
branch: cursor/company-trade-cart-22fb
id: l-921e1eee
scope: repo
status: active
src: agent
touches:
  - crates/ecom-api/tests/company_trade_cart.rs
  - crates/ecom-api/src/surfaces/store/mod.rs
  - crates/domains/ecom-checkout/src/lib.rs
---

## Decided
- After a buyer loses the company membership, `cart_list_drops_company_price_after_membership_loss` calls `GET /carts` first and asserts line `12.00`, `item_total` `72.00`, and `total` `72.00`. It then calls `GET /carts/{id}` as a separate check that the cart read still returns `12.00`. Listing first is what proves `cart_index` settled the stored company catalog price.

## Tried and ruled out
- Reading `GET /carts/{id}` before `GET /carts`: the cart read already settles and writes the base price back, so the later list would still show `12.00` and `72.00` if `cart_index` skipped settle.

## In the code
- `crates/ecom-api/tests/company_trade_cart.rs` `cart_list_drops_company_price_after_membership_loss`
- `crates/ecom-api/src/surfaces/store/mod.rs` `cart_index`, `cart_show`
- `crates/domains/ecom-checkout/src/lib.rs` `settle_company`
