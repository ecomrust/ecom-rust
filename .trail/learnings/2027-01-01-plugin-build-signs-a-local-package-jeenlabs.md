---
title: Plugin build signs a local package with the project key
author: JeenLabs
date: 2027-01-01
branch: cursor/plugin-authoring-and-management-22fb
id: l-430d656e
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - crates/ecom-app/Cargo.toml
  - crates/ecom-app/src/lib.rs
  - crates/ecom-cli/Cargo.toml
  - crates/ecom-cli/src/lib.rs
  - crates/ecom-plugin-host/Cargo.toml
  - crates/ecom-plugin-host/src/lib.rs
  - crates/ecom-plugin-host/src/package.rs
  - crates/ecom-plugin-host/tests/host.rs
  - crates/ecom-plugin-sdk/Cargo.toml
---

## Decided
- `ecom plugin new` writes a cdylib guest, a route, and a 32-byte key at `keys/local.sec`. `ecom plugin build` compiles the guest in release for `wasm32-wasip2`, writes `CHECKSUMS`, and signs the `.ecompkg` with that key. Production install still needs the matching public key in `plugins.trusted_keys`.
- `ecom plugin dev --once` rebuilds and installs with `--approve`. A running development server reloads when the registry generation changes, and skips that reload while SQLite holds a checkout transaction.
- The SDK `test` feature exposes `FakeHost`, which denies an HTTP host that was not granted.

## In the code:
- `crates/ecom-plugin-host/src/authoring.rs`
- `crates/ecom-cli/src/lib.rs`
- `crates/ecom-app/src/lib.rs` `plugin_dev`
- `crates/ecom-plugin-sdk/src/lib.rs` `test::FakeHost`
