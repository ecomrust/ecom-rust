---
title: Later port adapters take the plugin host in their constructor
author: JeenLabs
date: 2026-12-29
branch: cursor/port-assembly-limits-22fb
id: l-82dbfa56
scope: repo
status: active
replaces: l-7048e7eb
src: agent
touches:
  - README.md
  - crates/ecom-api/src/assembly.rs
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/middleware.rs
  - crates/ecom-api/src/state.rs
  - crates/ecom-api/tests/auth.rs
  - crates/ecom-api/tests/checkout_cart.rs
  - crates/ecom-app/src/config.rs
  - crates/ecom-app/src/secrets.rs
  - crates/ecom-app/tests/checkout_complete.rs
---

## Decided
- The server and API tests both build ports with `ecom_api::commerce_ports`. Two handwritten lists had drifted, so a port wired for tests was missing on the live server.
- Adapters that call providers take `plugins` in their constructor inside `commerce_ports`, as `Payments::new` does. Pricing, fulfillment, and platform should follow that when they start calling providers.
- `AppState::commerce` keeps the empty plugin host so existing API tests stay cheap. Tests that complete checkout use `AppState::commerce_with_plugins` with `ecom_test_support::fixture_plugins`.

## Tried and ruled out
- Carrying the handle on `Ports::plugins`: `PricingPort`, `FulfillmentPort`, and `SearchPort` methods never receive `&Ports`, so those adapters could not reach it.
- Making `ecom-plugin-host` a plain dependency of `ecom-test-support`: every crate's tests would then build Wasmtime, so it sits behind the `plugin-host` feature.

## Watch out
- Setup tokens and API-key peppers are process-local. A separate `ecom server` process cannot reuse keys issued by another process, so a live proof boots the same assembly in the test process.

## In the code:
- `crates/ecom-api/src/assembly.rs`
- `crates/ecom-api/src/state.rs`
- `crates/ecom-app/src/lib.rs`
- `crates/ecom-test-support/src/lib.rs`
