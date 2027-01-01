---
title: Live commerce ports must register payment and order adapters
author: JeenLabs
date: 2026-12-28
branch: cursor/checkout-complete-22fb
id: l-a0913431
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-inventory/src/lib.rs
  - crates/domains/ecom-inventory/src/sql.rs
  - crates/domains/ecom-orders/Cargo.toml
  - crates/domains/ecom-orders/src/lib.rs
  - crates/domains/ecom-payments/Cargo.toml
  - crates/domains/ecom-payments/src/lib.rs
  - crates/ecom-api/Cargo.toml
  - crates/ecom-api/src/error.rs
---

## Decided
- `commerce_ports` now takes the plugin handle and registers `OrderPort` plus `PaymentPort`.
- `AppState::commerce` registers the same ports with an empty host for cart tests. Complete tests boot `AppState::commerce_payments`, which installs bundled `ecom.payments`.
- The running server still assembles ports in `ecom-app`. Passing only `AppState::commerce` is not enough for a live complete.

## Tried and ruled out
- Leaving payment and order ports unimplemented on the live server: complete would fail after cart checkout already worked in API tests.

## In the code:
- `crates/ecom-app/src/lib.rs`
- `crates/ecom-api/src/state.rs`
