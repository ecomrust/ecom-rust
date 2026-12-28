---
title: Associate must reserve stock when it puts a cart in checkout
author: JeenLabs
date: 2026-12-28
branch: cursor/cart-checkout-reserve-22fb
id: l-39b0b5ab
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/ecom-api/src/surfaces/store/mod.rs
  - crates/ecom-api/tests/checkout_cart.rs
---

## Decided
- After associate writes `customer_id` and copies the customer email with `COALESCE(email, $2)`, reload the cart and, when it is in checkout, call the same `reserve_cart` path PATCH and add-item use.
- Associate takes inventory ports so the hold stays on the cart transaction. Insufficient stock maps to `out_of_stock`.

## Tried and ruled out
- Leaving reserve on PATCH only: associate copies the customer email onto a filled guest cart, which puts the cart in checkout, and `stock_reservations` stays empty. A second cart can then take the last unit.

## Watch out
- A cart is in checkout when it has an email or a ship address. Associate of a filled cart therefore reserves even if the shopper never PATCHed email.

## In the code:
- `crates/domains/ecom-checkout/src/lib.rs`
- `crates/ecom-api/src/surfaces/store/mod.rs`
- `crates/ecom-api/tests/checkout_cart.rs`
