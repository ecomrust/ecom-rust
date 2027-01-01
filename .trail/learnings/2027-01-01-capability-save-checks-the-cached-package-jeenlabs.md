---
title: Capability save checks the cached package before writing grants
author: JeenLabs
date: 2027-01-01
branch: cursor/plugin-authoring-and-management-22fb
id: l-c679b658
scope: repo
status: active
src: agent
touches:
  - crates/ecom-api/src/openapi.rs
  - crates/ecom-api/src/surfaces/admin/store_plugins.rs
  - crates/ecom-api/tests/store_plugins.rs
  - crates/ecom-app/src/portals.rs
  - crates/ecom-app/tests/plugin_sandbox.rs
  - crates/ecom-cli/tests/plugin_authoring.rs
  - crates/ecom-plugin-host/src/authoring.rs
  - crates/ecom-plugin-host/src/lib.rs
  - crates/ecom-plugin-host/src/lifecycle.rs
  - crates/ecom-plugin-host/src/management.rs
---

## Decided
- A capability save checks the cached plugin package under the plugin lock before it writes any grant. Activation reads that cache, and the install source directory can still exist after the cache is gone.
- `plugin build` reads `target_directory` from `cargo metadata`, so `CARGO_TARGET_DIR` and Cargo config both name the guest wasm.
- Enabling or disabling a store plugin bumps the registry generation, and reload loads the stored generation so `plugin_ui` and its ETag change.

## Tried and ruled out
- Checking the package with the source-directory fallback: that check passed after the cache was removed, then activation failed and left grants written.

## Watch out
- A retry of the same capability body must finish after a failed save, including when every row was already decided and activation did not run.

In the code: `decide_capabilities_locked`, `set_store_plugin`, `reload_installed`, `plugin_build`.
