---
title: Payment guests select the payment world with a compile cfg
author: JeenLabs
date: 2026-12-28
branch: cursor/offline-payment-plugin-22fb
id: l-49014001
scope: repo
status: active
src: agent
touches:
  - crates/ecom-plugin-host/src/lib.rs
  - crates/ecom-plugin-host/src/lifecycle.rs
  - crates/ecom-plugin-host/src/runtime.rs
  - crates/ecom-plugin-sdk/src/lib.rs
  - wit/v1/providers.wit
  - wit/v1/world.wit
---

## Decided
- Keep `ecom-plugin-sdk` generating the `tax` world by default so `plugins/ecom.tax` still compiles.
- Payment guests pass `--cfg ecom_plugin_payment` so the same SDK crate generates the `payment` world. A Cargo feature would need `crates/ecom-plugin-sdk/Cargo.toml`, which this payments slice does not own.
- Host payment invoke is instance-per-call, matching lifecycle self-test. The component bytes are cached at install because the registry stores only the digest.

## Tried and ruled out
- A combined world that exports both `tax-provider` and `payment-provider`: the tax guest would have to implement payment exports.
- Relying on the guest `.cargo/config.toml` alone: `cargo build --manifest-path` from the repo root does not load that config, so the SDK stayed on the tax world.

## In the code
- `crates/ecom-plugin-sdk/src/lib.rs`
- `crates/ecom-plugin-host/src/runtime.rs`
- `wit/v1/providers.wit`
- `wit/v1/world.wit`
