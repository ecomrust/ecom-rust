---
title: Plugin calls use one pinned registry snapshot
author: Cursor
date: 2026-12-31
branch: cursor/plugin-snapshot-swap-22fb
id: l-0e3582b8
scope: repo
status: active
src: agent
touches:
  - crates/ecom-kernel/src/plugins.rs
  - crates/ecom-plugin-host/src/lifecycle.rs
  - crates/ecom-api/src/middleware.rs
  - crates/ecom-jobs/src/workers.rs
---

## Decided
- The live plugin set is an immutable registry snapshot held in `std::sync::RwLock<Arc<_>>`. Middleware and each job take that snapshot once. Provider calls resolve the plugin from the snapshot pinned on the task, not from the live map.
- Activate compiles and self-tests first, then moves the previous active version to standby and writes `previous_version_id`. Rollback swaps active and standby. Uninstall disables the plugin and keeps data until purge.
- A non-bundled active row reloads from the stored package under the host cache directory. A compile or self-test failure leaves the previous loaded plugin serving.
- On PostgreSQL, listing stores for bundled-default uninstall uses `list_store_ids`. The owner CLI role falls back to `SET LOCAL ROLE ecom_system` because FORCE RLS hides `stores` and `ecom_owner` cannot `SET ROLE ecom_app`.

## Tried and ruled out
- Adding `arc-swap`: the plan keeps the snapshot holder on `std::sync`.
- Looking up the live plugin map on each provider call: two calls in one request could then observe two versions after a swap.
- Skipping non-bundled rows on reload: a later process start would drop a third-party plugin that is still active.
