---
title: Server and API tests share one commerce port assembly
author: JeenLabs
date: 2026-12-29
branch: cursor/port-assembly-limits-22fb
id: l-7048e7eb
scope: repo
status: active
replaces: l-62991282
src: agent
touches:
  - Cargo.lock
  - crates/ecom-api/Cargo.toml
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/state.rs
  - crates/ecom-api/tests/checkout_cart.rs
  - crates/ecom-app/Cargo.toml
  - crates/ecom-app/src/lib.rs
  - crates/ecom-app/tests/checkout_complete.rs
  - crates/ecom-kernel/src/lib.rs
  - crates/ecom-kernel/src/ports.rs
---

## Decided
- The server and API tests both build ports with `ecom_api::commerce_ports`. Two handwritten lists had drifted, so a port wired for tests was missing on the live server.
- The plugin host handle rides on `Ports::plugins`. Domain adapters are mostly unit structs that already receive `&Ports`, so pricing, fulfillment, and platform reach providers through it without new constructors.
- `AppState::commerce` keeps the empty plugin host so existing API tests stay cheap. Tests that complete checkout use `AppState::commerce_with_plugins` with `ecom_test_support::fixture_plugins`.

## Tried and ruled out
- Making `ecom-plugin-host` a plain dependency of `ecom-test-support`: every crate's tests would then build Wasmtime, so it sits behind the `plugin-host` feature.

## Watch out
- Setup tokens and API-key peppers are process-local. A separate `ecom server` process cannot reuse keys issued by another process, so a live proof boots the same assembly in the test process.

## In the code:
- `crates/ecom-api/src/assembly.rs`
- `crates/ecom-api/src/state.rs`
- `crates/ecom-app/src/lib.rs`
- `crates/ecom-kernel/src/ports.rs`
- `crates/ecom-test-support/src/lib.rs`
