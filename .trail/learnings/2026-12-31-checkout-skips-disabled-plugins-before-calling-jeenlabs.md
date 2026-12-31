---
title: Checkout skips disabled plugins before calling them
author: JeenLabs
date: 2026-12-31
branch: cursor/plugin-extension-points-22fb
id: l-e7998fcc
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-identity/src/access.rs
  - crates/ecom-api/src/middleware.rs
  - crates/ecom-api/src/surfaces/plugins.rs
  - crates/ecom-api/tests/plugin_extensions.rs
  - crates/ecom-jobs/src/workers.rs
  - crates/ecom-kernel/src/lib.rs
  - crates/ecom-kernel/src/permissions.rs
  - crates/ecom-kernel/src/plugins.rs
  - crates/ecom-kernel/tests/ports_registry.rs
---

## Decided
- Read enabled plugin ids on the cart transaction and pass that list into checkout requirement evaluation. The host then skips a plugin the store has not enabled before it calls the guest. A disabled plugin that fails evaluation must not fail the cart read.
## Tried and ruled out
- Letting the host open a second SQLite connection for `store_plugins` while checkout holds the cart transaction: that checkout waits behind the held connection.
## In the code
- `crates/domains/ecom-checkout/src/lib.rs` `evaluate` and `crates/ecom-plugin-host/src/extensions.rs` `checkout_requirements`.
