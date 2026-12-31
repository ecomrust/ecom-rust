---
title: Checkout requirement lookup stays on the cart transaction
author: JeenLabs
date: 2026-12-31
branch: cursor/plugin-extension-points-22fb
id: l-faa70982
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/ecom-api/src/assembly.rs
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/middleware.rs
  - crates/ecom-api/src/routing.rs
  - crates/ecom-api/src/surfaces.rs
  - crates/ecom-jobs/src/workers.rs
  - crates/ecom-kernel/src/permissions.rs
  - crates/ecom-kernel/src/plugins.rs
---

## Decided
- Do not open a second SQLite connection to read `store_plugins` while checkout already holds the cart transaction. That wait hits the pool timeout and surfaces as plugin_unavailable. Checkout filters plugin requirements against enabled rows on its own transaction.
## Tried and ruled out
- Reading `store_plugins` through the host pool during cart create: the cart write already holds the SQLite connection.
## In the code:
- `checkout_requirements` in `crates/ecom-plugin-host/src/extensions.rs` and `enabled_plugins` in `crates/domains/ecom-checkout/src/lib.rs`.
