---
title: Reload rereads the active plugin row after the lock
author: JeenLabs
date: 2026-12-31
branch: cursor/plugin-extension-points-22fb
id: l-608092ad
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
- After taking the per-plugin lock, reload reads the active installation again. A concurrent bundled upgrade that used the row listed before the lock retired the previous version instead of leaving it standby.
## In the code:
- `reload_installed` in `crates/ecom-plugin-host/src/lifecycle.rs`.
