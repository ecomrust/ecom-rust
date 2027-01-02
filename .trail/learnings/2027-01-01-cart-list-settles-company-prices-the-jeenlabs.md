---
title: Cart list settles company prices the same way a cart read does
author: JeenLabs
date: 2027-01-01
branch: cursor/company-trade-cart-22fb
id: l-9be88b98
scope: repo
status: active
src: agent
touches:
  - crates/ecom-api/src/surfaces/store/mod.rs
  - crates/ecom-api/tests/company_trade_cart.rs
  - crates/domains/ecom-checkout/src/lib.rs
---

## Decided
- `GET /carts` settles each listed cart with `settle_company` and then reloads it, the same way `GET /carts/{id}` does. After a signed-in customer can no longer buy for the cart company, the list must not keep the company catalog line price or total.

## Tried and ruled out
- Returning the bodies loaded by `list_open`: those bodies keep the stored company catalog prices after membership is gone, while `GET /carts/{id}` already drops them.

## In the code
- `crates/ecom-api/src/surfaces/store/mod.rs` `cart_index`, `cart_show`
- `crates/domains/ecom-checkout/src/lib.rs` `settle_company`
- `crates/ecom-api/tests/company_trade_cart.rs` `cart_list_drops_company_price_after_membership_loss`
