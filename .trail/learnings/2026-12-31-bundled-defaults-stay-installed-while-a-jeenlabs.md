---
title: Bundled defaults stay installed while a live store uses them
author: JeenLabs
date: 2026-12-31
branch: cursor/plugin-snapshot-swap-22fb
id: l-df821fa0
scope: repo
status: active
replaces: l-9493e83e
src: agent
touches:
  - crates/ecom-plugin-host/src/lifecycle.rs
  - crates/ecom-plugin-host/tests/host.rs
  - crates/ecom-app/tests/plugin_lifecycle.rs
---

## Decided
- Mutating API requests clone the request snapshot into `tokio::spawn` and run the handler inside `with_plugin_snapshot`.
- Activate, rollback, uninstall, purge, and reload take a per-plugin lock, then publish the version the database marks active.
- A bundled default that provides tax, delivery-rate, or email-delivery cannot be uninstalled while any live store exists, because checkout, delivery quotes, and mail always use those providers. Payments still refuses uninstall only when a store enables the plugin or keeps a payment method for it.
- Installing a package reuses a kept `plugin_versions` row with the same digest or version, so uninstall then install of the same package works. Purge deletes those kept version rows and their capability rows.

## Tried and ruled out
- Treating only `store_plugins` and payment methods as selection: tax, shipping, and email then uninstall while a live store still quotes them.
- Inserting a new version row on reinstall after uninstall: SQLite rejects the kept digest and PostgreSQL rejects the kept version.
