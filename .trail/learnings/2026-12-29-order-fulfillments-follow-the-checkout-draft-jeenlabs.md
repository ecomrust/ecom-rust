---
title: Order fulfillments follow the checkout draft and keep shipped units on the addressed record
author: JeenLabs
date: 2026-12-29
branch: cursor/order-fulfillment-22fb
id: l-abfc89a2
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-fulfillment/src/fulfill.rs
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-inventory/src/ship.rs
  - crates/domains/ecom-orders/src/lib.rs
---

## Decided
- Cart fulfillments stay on `delivery_rates`. `transfer_owner` creates the fulfillment row on the checkout draft with the same id, and `return_to_cart` deletes that row and hands the rates back, so a declined payment leaves the cart's choice intact.
- `Checkout` holds the fulfillment port because `CartPort::lock_for_edit` receives no ports and still has to discard an abandoned draft.
- A partial fulfillment ships the addressed record and moves the remainder to a new unfulfilled one. A concurrent or repeated request for the same id then finds it fulfilled and ships nothing more.
- Shipping writes a `shipped` movement for on-hand stock and a `released` movement for the allocation it consumes, and shrinks the order's allocation row so a later order cancel releases only what remains.
- An order counts as paid when completed payments and pending manual-capture payments cover its total, since offline payments are only authorized at checkout.

## Tried and ruled out
- Moving the shipped units to a new fulfillment left the addressed record unfulfilled, so a second concurrent request shipped another share.

## Watch out
- Fulfillment writes lock the order before any read, because a SQLite transaction that has read cannot upgrade to a writer.
- The fulfill route reports `insufficient_stock` itself, since the shared error mapping turns that code into `out_of_stock` for checkout.

## In the code:
- `crates/domains/ecom-fulfillment/src/fulfill.rs`
- `crates/domains/ecom-inventory/src/ship.rs`
- `crates/domains/ecom-checkout/src/lib.rs`: `rollback_draft`
