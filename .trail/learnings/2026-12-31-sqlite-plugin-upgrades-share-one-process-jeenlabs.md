---
title: SQLite plugin upgrades share one process lock
author: JeenLabs
date: 2026-12-31
branch: cursor/plugin-extension-points-22fb
id: l-1782fb28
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
- Serialize SQLite plugin install and reload with a process-wide mutex per plugin id. Two `Host` objects in one process otherwise both activate a bundled upgrade, and the second activation retires the previous version instead of leaving it on standby.
## Tried and ruled out
- Rereading the active row after the per-host lock: each host still held its own mutex, so the two reloads did not wait for each other.
## In the code
- `crates/ecom-plugin-host/src/lifecycle.rs` `sqlite_plugin_mutex` and `lock_plugin`.
