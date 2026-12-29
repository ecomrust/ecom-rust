---
title: "Completion retries when a cart's delivery quote goes stale midway"
author: JeenLabs
date: 2026-12-29
branch: cursor/delivery-rates-22fb
id: l-29bab3ba
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - README.md
  - crates/domains/ecom-checkout/src/delivery.rs
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-fulfillment/Cargo.toml
  - crates/domains/ecom-fulfillment/src/calculator.rs
  - crates/domains/ecom-fulfillment/src/config.rs
  - crates/domains/ecom-fulfillment/src/quoting.rs
  - crates/domains/ecom-fulfillment/src/sql.rs
  - crates/domains/ecom-fulfillment/tests/delivery.rs
---

## Decided
- `complete` checks the delivery quote during preflight and again under the cart lock. A stale quote releases the transaction, requotes, and retries, ending in `cart_changed` if it keeps changing. One check at the start raced with edits that commit before their requote.
- Every route that returns an existing cart goes through `edited_cart`, which requotes a stale cart after committing.
- Calculator and provider amounts use the currency's own number of decimals, because `Money::parse` rejects `5.00` for currencies such as JPY.
- Offers whose cost would push the cart total past the money limit are left out, since the quote is applied after the edit has committed.

## In the code:
- `crates/domains/ecom-checkout/src/delivery.rs`
- `crates/ecom-api/src/surfaces/store/mod.rs`
- `crates/domains/ecom-fulfillment/src/sql.rs`
- `crates/domains/ecom-fulfillment/src/quoting.rs`
