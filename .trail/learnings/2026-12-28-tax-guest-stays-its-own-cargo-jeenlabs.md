---
title: Tax guest stays its own Cargo workspace
author: JeenLabs
date: 2026-12-28
branch: cursor/ecom-tax-guest-22fb
id: l-91c0c98b
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - Cargo.toml
  - crates/ecom-plugin-sdk/Cargo.toml
  - crates/ecom-plugin-sdk/src/lib.rs
---

## Decided
- Keep `plugins/ecom.tax` as its own Cargo workspace with `[workspace]` in `plugins/ecom.tax/Cargo.toml`. A root workspace member writes the wasm under the repo `target/`, and the guest build check looks under `plugins/ecom.tax/target/wasm32-wasip2`.
- Pin `wit-bindgen` at `=0.64.1` in the root workspace and in the guest lockfile. The guest path-depends on `ecom-plugin-sdk`, which generates the `ecom:plugin@1.0.0` `tax` world and exports lifecycle through `export_plugin!`.
- Generate bindings in `ecom-plugin-sdk` and call `$crate::export!($ty with_types_in $crate)` from the guest. `export!` matches an ident, not a type.

## Tried and ruled out
- Adding `plugins/ecom.tax` as a root workspace member: the wasm artifact then lands in the workspace `target/`, and `plugins/ecom.tax/target` stays empty.

## Watch out
- Commit `plugins/ecom.tax/Cargo.lock`. Do not commit `plugins/ecom.tax/target/`.
- `wit-bindgen` 0.64 puts imported types at `ecom::plugin::types` and export traits at `exports::ecom::plugin::{lifecycle,tax_provider}`.

In the code: `plugins/ecom.tax/Cargo.toml`, `crates/ecom-plugin-sdk/src/lib.rs`, `wit/v1/world.wit`.
