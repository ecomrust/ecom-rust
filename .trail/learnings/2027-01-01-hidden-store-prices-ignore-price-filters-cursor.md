---
title: Hidden store prices ignore price filters instead of applying them
author: Cursor
date: 2027-01-01
branch: cursor/trade-channel-gating-22fb
id: l-ce124bfb
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-catalog/src/browse.rs
  - crates/domains/ecom-platform/src/lib.rs
  - crates/domains/ecom-stores/src/lib.rs
  - crates/ecom-api/src/error.rs
  - crates/ecom-api/src/middleware.rs
  - crates/ecom-api/src/surfaces/store/mod.rs
  - crates/ecom-api/tests/commerce_providers.rs
  - crates/ecom-db/src/entities/mod.rs
  - crates/ecom-db/src/guard.rs
  - crates/ecom-db/src/migrations/mod.rs
---

## Decided
- On a prices-hidden channel, Store product lists ignore `filter[price]` so a guest cannot learn a hidden amount from which products remain. A visible channel still applies the same filter.
- Hide money fields on Store JSON after the handler writes the body, because catalog and cart responses carry amounts in more than one shape.
- A setup publishable key is bound to the default channel. A trade-channel Store test uses an unbound key and `X-Ecom-Channel`.

## Tried and ruled out
- Applying the price filter to hidden products and then nulling the amounts: the remaining set still revealed which products were under the bound.

## In the code
- `crates/domains/ecom-catalog/src/browse.rs` `store_products_for`
- `crates/ecom-api/src/middleware.rs` `hide_store_prices`, `gate_storefront`
- `crates/ecom-api/tests/trade_channel.rs`
