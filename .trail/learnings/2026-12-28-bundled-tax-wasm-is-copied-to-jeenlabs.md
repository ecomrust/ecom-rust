---
title: Bundled tax wasm is copied to the manifest component path
author: JeenLabs
date: 2026-12-28
branch: cursor/plugin-host-install-22fb
id: l-103bbf1d
scope: repo
status: active
src: agent
touches:
  - crates/ecom-plugin-host/tests/host.rs
  - crates/ecom-plugin-host/build.rs
  - crates/ecom/build.rs
  - crates/ecom-plugin-host/src/runtime.rs
  - Cargo.toml
---

## Decided
- Keep `plugins/ecom.tax` as its own Cargo workspace. The guest still emits `ecom_tax.wasm` under `plugins/ecom.tax/target/wasm32-wasip2/debug/`. Host and binary build scripts copy that file to `component.wasm` so it matches `plugin.toml`.
- Disable Wasmtime default features and omit the `threads` feature. Wasmtime 52 enables wasm threads by default; the host engine also uses the component model, pooling allocator, fuel, and epoch interruption.
- Match manifest `host_api` as a SemVer requirement against `1.0.0`. A mismatch returns `incompatible_host_api` before the component is compiled.

## Tried and ruled out
- Renaming the guest crate so Cargo emits `component.wasm`: the current crate name is `ecom-tax`, and packaging can place the built file at the manifest path without changing the guest workspace.

## Watch out
- Production `ecom migrate` still needs a superuser `GRANT ecom_system TO ecom_owner`.
- WASI defaults allow TCP/UDP with addresses denied. The host turns TCP, UDP, and IP name lookup off and never preopens dirs or inherits env, args, or network.

In the code: `crates/ecom-plugin-host/build.rs`, `crates/ecom/build.rs`, `crates/ecom-plugin-host/src/runtime.rs`, `Cargo.toml`.
