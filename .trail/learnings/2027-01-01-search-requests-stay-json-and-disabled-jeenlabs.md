---
title: Search requests stay JSON and disabled store plugins stay unused
author: JeenLabs
date: 2027-01-01
branch: cursor/bundled-commerce-providers-22fb
id: l-e86caf00
scope: repo
status: active
src: agent
touches:
  - README.md
  - crates/domains/ecom-inventory/src/lib.rs
  - crates/domains/ecom-inventory/tests/ledger.rs
  - crates/ecom-api/tests/commerce_providers.rs
  - crates/ecom-plugin-host/src/imports.rs
  - crates/ecom-plugin-host/src/lib.rs
  - plugins/ecom.search/Cargo.lock
  - plugins/ecom.search/Cargo.toml
  - plugins/ecom.search/src/lib.rs
  - crates/domains/ecom-pricing/src/lib.rs
---

## Decided
- The search guest builds the `search-products` body with a JSON serializer, because a hand escape of only quotes and backslashes left a newline as invalid JSON.
- The host refuses a search request that is not JSON instead of searching the raw body.
- Availability reads `on_hand` from the inventory plugin and still subtracts the core hold, because the plugin row does not carry reserved or allocated counts.
- `invoke_provider` refuses a plugin whose store row is `disabled`. A missing store row still proceeds, so host tests without a store plugin row keep working. Pricing falls back to the internal read only when no pricing provider is installed.

## Tried and ruled out
- Returning the plugin `on_hand` alone: after 3 of 5 units were allocated, that answer would be 5 and would drop the reserved subtraction.
- Falling back to internal prices when the store disabled `ecom.pricing`: the stored amount matches the plugin amount, so a disabled plugin would still look priced.

In the code: `plugins/ecom.search/src/lib.rs`, `crates/ecom-plugin-host/src/imports.rs`, `crates/domains/ecom-inventory/src/lib.rs`, `crates/ecom-plugin-host/src/lib.rs`, `crates/domains/ecom-pricing/src/lib.rs`.
