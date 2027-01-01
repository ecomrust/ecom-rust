---
title: Payment invoke stays on the kernel PluginHost trait
author: JeenLabs
date: 2026-12-28
branch: cursor/commerce-ports-22fb
id: l-da9d507e
scope: repo
status: active
src: agent
touches:
  - crates/ecom-api/src/state.rs
  - crates/ecom-api/tests/auth.rs
  - crates/ecom-api/tests/channel.rs
  - crates/ecom-api/tests/idempotency.rs
  - crates/ecom-api/tests/openapi.rs
  - crates/ecom-api/tests/secret_key.rs
  - crates/ecom-api/tests/store.rs
  - crates/ecom-api/tests/tenant.rs
  - crates/ecom-app/src/config.rs
  - crates/ecom-app/src/lib.rs
---

## Decided
- `PluginHost` gains `invoke_payment_provider`. Payments will call it through `Kernel`, never Wasmtime.
- The method has a default that returns `plugin_unavailable`, so `ecom-plugin-host` `Host` keeps compiling until the payments plugin plan implements the call.
- `EmptyPluginHost` returns the same stable unavailable error.
- `AppState` carries `Kernel` so later handlers can reach Ports. Foundation tests use `AppState::foundation`, which boots unimplemented ports and `EmptyPluginHost`.

## Tried and ruled out
- A required trait method: `Host` implements `PluginHost`, so a required method would force an edit in `ecom-plugin-host`, which this slice does not own.

## In the code
- `crates/ecom-kernel/src/plugins.rs`
- `crates/ecom-api/src/state.rs`
- `crates/ecom-app/src/lib.rs`
