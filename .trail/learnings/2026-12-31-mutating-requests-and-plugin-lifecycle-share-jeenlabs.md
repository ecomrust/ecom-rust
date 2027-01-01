---
title: Mutating requests and plugin lifecycle share one snapshot
author: JeenLabs
date: 2026-12-31
branch: cursor/plugin-snapshot-swap-22fb
id: l-9493e83e
scope: repo
status: active
replaces: l-0e3582b8
src: agent
touches:
  - crates/ecom-api/src/middleware.rs
  - crates/ecom-plugin-host/src/lifecycle.rs
  - crates/ecom-api/tests/plugin_snapshot.rs
  - crates/ecom-plugin-host/tests/host.rs
---

## Decided
- Mutating API requests run on `tokio::spawn`, which does not inherit task-local storage. Middleware clones the request `PluginSnapshot` into that spawn and runs the handler inside `with_plugin_snapshot`, so later provider calls still resolve from the pin.
- Activate, capability approval, rollback, uninstall, purge, and reload take a per-plugin in-process mutex. On PostgreSQL they also hold `pg_advisory_xact_lock` on an open global transaction, because a session lock taken on a pooled connection would be released when the connection returns. After those transactions, the live snapshot is published from the version the database currently marks active.
- A bundled default can be uninstalled unless a live store still selects it through an enabled `store_plugins` row or a payment method whose provider is that plugin. Store listing pages `list_store_ids` until a short page.

## Tried and ruled out
- Treating any live store as a selection of a bundled default: uninstall then fails while stores exist even when none use the plugin.
- Publishing the guest compiled by the activate that finished last: on PostgreSQL two concurrent installs can leave the database on one version and the live map on the other.
- Reinstalling the same bundled digest after uninstall in the selection test: `plugin_versions` keeps the old digest, so the test uses a second database for the selected case.
