---
title: Guest worlds are chosen by SDK features and provider calls convert JSON by type
author: JeenLabs
date: 2026-12-29
branch: cursor/plugin-host-imports-22fb
id: l-111b5cb1
scope: repo
status: active
replaces: l-49014001
src: agent
touches:
  - Cargo.lock
  - Cargo.toml
  - crates/ecom-app/src/config.rs
  - crates/ecom-app/src/lib.rs
  - crates/ecom-kernel/Cargo.toml
  - crates/ecom-kernel/src/lib.rs
  - crates/ecom-kernel/src/plugins.rs
  - crates/ecom-kernel/src/ports.rs
  - crates/ecom-plugin-host/Cargo.toml
  - crates/ecom-plugin-host/build.rs
---

## Decided
- Each guest enables one `ecom-plugin-sdk` feature (`payment`, `delivery-rate`, `email-delivery`); without one the SDK generates the tax world. The `ecom_plugin_payment` cfg still selects payment for the payment fixture.
- Nested guest builds set `CARGO_ENCODED_RUSTFLAGS` to an empty value so the parent build's flags cannot reach the guest.
- `Plugins::invoke_provider` converts the JSON payload using the export's component types, so new provider operations need no host switch. `invoke_payment_provider` stays on the trait because payment test doubles override it, and `Host` forwards it to `invoke_provider`.
- Changing a guest, the SDK, or WIT changes the component digest. Bump the guest's `plugin.toml` version in the same commit, or an existing installation refuses to boot.
- Register new bundled guests in `BUNDLED_PLUGINS` and in both `build.rs` files.

## In the code:
- `crates/ecom-plugin-sdk/src/lib.rs`
- `crates/ecom-plugin-host/src/runtime.rs`
- `crates/ecom-plugin-host/src/convert.rs`
- `crates/ecom-plugin-host/src/package.rs`
- `crates/ecom-plugin-host/build.rs`
- `crates/ecom/build.rs`
