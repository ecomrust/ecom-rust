---
title: Guest builds strip symbols and remap paths so digests stay stable
author: JeenLabs
date: 2026-12-29
branch: cursor/plugin-host-imports-22fb
id: l-246142f4
scope: repo
status: active
src: agent
touches:
  - README.md
  - crates/ecom-app/Cargo.toml
  - crates/ecom-app/src/config.rs
  - crates/ecom-app/src/lib.rs
  - crates/ecom-app/tests/checkout_complete.rs
  - crates/ecom-app/tests/shopper_flow.rs
  - crates/ecom-kernel/src/lib.rs
  - crates/ecom-kernel/src/plugins.rs
  - crates/ecom-plugin-host/build.rs
  - crates/ecom-plugin-host/src/convert.rs
---

## Decided
- Both guest build scripts pass `-C strip=symbols` and remap the repository root and Cargo home. Cargo otherwise hashes the absolute SDK path into symbol names, and a rebuild elsewhere changed the component digest.
- A bundled plugin with the same version and a different digest still fails startup. Replacing it silently would let two servers built differently overwrite each other and would hide a guest change that skipped its version bump.
- When an upgrade returns to a component an earlier row already holds, that row is reactivated with the new version, because `(plugin_id, digest)` is unique.
- `Kernel::with_ports` attaches `PortServices`, so every assembled server and test kernel serves tax rates and binding secrets.

## In the code:
- `crates/ecom-plugin-host/build.rs`
- `crates/ecom/build.rs`
- `crates/ecom-plugin-host/src/lifecycle.rs`
- `crates/ecom-kernel/src/lib.rs`
