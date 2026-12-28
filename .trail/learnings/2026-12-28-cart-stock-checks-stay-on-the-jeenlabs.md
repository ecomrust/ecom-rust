---
title: Cart stock checks stay on the open cart transaction
author: JeenLabs
date: 2026-12-28
branch: cursor/cart-checkout-reserve-22fb
id: l-e301e87a
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - crates/domains/ecom-checkout/Cargo.toml
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-customers/Cargo.toml
  - crates/domains/ecom-customers/src/lib.rs
  - crates/domains/ecom-identity/src/lib.rs
  - crates/domains/ecom-identity/src/setup.rs
  - crates/domains/ecom-identity/src/tokens.rs
  - crates/domains/ecom-inventory/src/lib.rs
  - crates/ecom-api/Cargo.toml
---

## Decided
- Guest cart tokens are `ct_` plus unpadded base32 of HMAC-SHA256 over store id, cart id, and a 16-byte nonce. The stored value is SHA-256 of that token, compared in constant time.
- Add-to-cart stock checks run on the cart transaction. `InventoryPort::availability` opens its own read transaction, and SQLite then waits on the writer until the busy timeout.
- Entering checkout, when the cart has an email or shipping address, releases and re-reserves the cart lines. A second cart that takes the last unit is refused with `out_of_stock`.
- Setup seeds one default delivery method and one offline payment method so requirements can clear `delivery_method_required` and `payment_method_unavailable`.
- Customer register and login live in identity because that crate already hashes passwords and issues JWTs. The customers crate cannot depend on identity.

## Tried and ruled out
- Calling inventory availability from add-item while the cart write transaction was open: SQLite deadlocked for about 30 seconds and the handler returned 500.
- Binding PostgreSQL money columns as plain text: numeric columns reject a text parameter unless the SQL casts it.

## Watch out
- PostgreSQL customer login must select `customers.id` as text. The identity UUID reader expects a string, not a UUID value.
- The live server registers cart and customer ports in `commerce_ports`, matching the API test helper.

## In the code:
- `crates/domains/ecom-checkout/src/token.rs`
- `crates/domains/ecom-checkout/src/lib.rs`
- `crates/domains/ecom-inventory/src/lib.rs`
- `crates/domains/ecom-identity/src/customer.rs`
- `crates/ecom-app/src/lib.rs`
