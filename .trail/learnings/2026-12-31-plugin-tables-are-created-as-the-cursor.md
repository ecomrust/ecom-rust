---
title: Plugin tables are created as the owner after the install row commits
author: Cursor
date: 2026-12-31
branch: cursor/plugin-tables-and-fields-22fb
id: l-05106fc4
scope: repo
status: active
src: agent
touches:
  - crates/ecom-api/src/surfaces/admin/catalog.rs
  - crates/ecom-api/tests/plugin_snapshot.rs
  - crates/ecom-db/src/guard.rs
  - crates/ecom-db/src/migrations/mod.rs
  - crates/ecom-db/src/pool.rs
  - crates/ecom-db/src/schema/mod.rs
  - crates/ecom-db/tests/isolation.rs
  - crates/ecom-kernel/src/lib.rs
  - crates/ecom-plugin-host/src/imports.rs
  - crates/ecom-plugin-host/src/lib.rs
---

## Decided
- Apply plugin migration DDL on a connection that can create tables. The application role cannot `CREATE TABLE`, so PostgreSQL plugin DDL reconnects as `ecom_owner` from `ECOM_DATABASE__MIGRATION_URL` or by rewriting `ecom_app` to `ecom_owner`.
- Commit the plugin installation before that DDL. A second connection cannot see an uncommitted installation row, and `plugin_migrations` references it.
- Apply those migrations before opening the activation transaction. SQLite holds one pooled connection for a transaction, and a second checkout times out.
- Rebuild the callable schema from the stored migration text. `plugin_migrations.operations` keeps the TOML, sometimes as a JSON string, so the storage import decodes that string before parsing.

In the code: `crates/ecom-plugin-host/src/plugin_data.rs`, `crates/ecom-plugin-host/src/lifecycle.rs`, `crates/ecom-db/src/schema/declarative.rs`.
