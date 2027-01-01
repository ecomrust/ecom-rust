---
title: Store cart access stays on the request channel
author: Cursor
date: 2027-01-01
branch: cursor/company-trade-cart-22fb
id: l-cf82e8c8
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-catalog/src/browse.rs
  - crates/domains/ecom-catalog/src/csv.rs
  - crates/domains/ecom-catalog/src/lib.rs
  - crates/domains/ecom-catalog/src/media.rs
  - crates/domains/ecom-catalog/src/sql.rs
  - crates/domains/ecom-checkout/src/delivery.rs
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-checkout/src/purchase.rs
  - crates/domains/ecom-checkout/src/sql.rs
  - crates/domains/ecom-checkout/src/stored_value.rs
---

## Decided
- A Store cart or order read, edit, payment, complete, return, or customer order list uses only the request channel. A shop cart token on the trade key, or a trade cart on the shop key, returns 404 so the shop cart and the trade cart stay separate.
- A signed-in `POST /carts` attaches the customer and stamps an explicit `company_id` the customer may buy for, or the customer's only buying membership. A guest `company_id` is refused. Completion copies `company_id` and `po_number` onto the order, and a company that requires a PO number still blocks checkout until the number is set.
- `GET /carts` lists that customer's open carts on the request channel only.

## Tried and ruled out
- Letting `authorize` accept a cart token on any channel: a trade publishable key could open the shop cart and mix the two carts.

## In the code
- `crates/domains/ecom-checkout/src/lib.rs` `require_channel`, `stamp_created`, `list_open`
- `crates/ecom-api/src/surfaces/store/mod.rs` `authorize_cart`, `cart_create`, `cart_index`
