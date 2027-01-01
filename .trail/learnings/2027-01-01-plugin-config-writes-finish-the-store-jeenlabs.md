---
title: Plugin config writes finish the store lookup before opening a transaction
author: JeenLabs
date: 2027-01-01
branch: cursor/plugin-authoring-and-management-22fb
id: l-ad4f959c
scope: repo
status: active
src: agent
touches:
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/state.rs
  - crates/ecom-api/src/surfaces/admin/mod.rs
  - crates/ecom-app/src/secrets.rs
  - crates/ecom-kernel/src/permissions.rs
  - crates/ecom-kernel/src/plugins.rs
  - crates/ecom-kernel/tests/permissions.rs
  - crates/ecom-plugin-host/src/lib.rs
  - crates/ecom-plugin-host/src/lifecycle.rs
---

## Decided
- Admin plugin config looks up the installation id before it opens the store transaction, because SQLite keeps a small pool and holding the store transaction while starting a global lookup fails with a pool timeout.

## In the code:
- `crates/ecom-plugin-host/src/management.rs` `configure_store_plugin`
