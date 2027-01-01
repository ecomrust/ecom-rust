---
title: Nested guest builds must set encoded rustflags
author: JeenLabs
date: 2026-12-28
branch: cursor/offline-payment-plugin-22fb
id: l-ee2ed3e2
scope: repo
status: active
src: agent
touches:
  - crates/ecom-app/src/lib.rs
  - crates/ecom-cli/src/lib.rs
  - crates/ecom-plugin-host/build.rs
  - crates/ecom-plugin-host/src/lib.rs
  - crates/ecom-plugin-host/src/package.rs
  - crates/ecom-plugin-host/tests/payments.rs
  - crates/ecom/build.rs
---

## Decided
- Build `plugins/ecom.payments` from host and binary `build.rs` with `CARGO_ENCODED_RUSTFLAGS=--cfg ecom_plugin_payment`. Cargo ignores `RUSTFLAGS` when the parent build already set the encoded variable, so the payment guest otherwise compiles against the tax world.
- Keep the payments guest in its own workspace and copy `ecom_payments.wasm` to `component.wasm`, same as tax.

## Tried and ruled out
- Setting only `RUSTFLAGS` in the nested `cargo build`: the parent host build exports `CARGO_ENCODED_RUSTFLAGS`, and the guest then missed `payment_provider`.

## In the code
- `crates/ecom-plugin-host/build.rs`
- `crates/ecom/build.rs`
- `plugins/ecom.payments/Cargo.toml`
