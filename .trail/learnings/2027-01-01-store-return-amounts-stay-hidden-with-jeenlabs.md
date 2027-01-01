---
title: Store return amounts stay hidden with the rest of the price
author: JeenLabs
date: 2027-01-01
branch: cursor/trade-channel-gating-22fb
id: l-185ca6d2
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-catalog/src/browse.rs
  - crates/ecom-api/src/middleware.rs
  - crates/ecom-api/tests/trade_channel.rs
---

## Decided
- A prices-hidden Store response nulls `refund_total`, `refundable_total`, `settlement_amount`, and `pre_tax_amount` with the other money keys. A return otherwise shows the same line amount the order already hid.
- An unfiltered Store product list, and every list while prices are hidden, pages the kept ids and prices only that page. Load and price every kept product only when a visible channel applies `filter[price]`.

## Tried and ruled out
- Completing a trade-channel checkout on `AppState::commerce` without fixture payment plugins: complete returned `provider_outcome_unknown`.

## In the code
- `crates/ecom-api/src/middleware.rs` `money_key`
- `crates/domains/ecom-catalog/src/browse.rs` `store_products_for`
- `crates/ecom-api/tests/trade_channel.rs` `prices_hidden_return_hides_refund_amounts`
