---
title: Purge sets the store before deleting custom field rows
author: JeenLabs
date: 2026-12-31
branch: cursor/plugin-tables-and-fields-22fb
id: l-3649d8ce
scope: repo
status: active
src: agent
touches:
  - crates/ecom-api/src/surfaces/admin/catalog.rs
  - crates/ecom-api/src/surfaces/store/mod.rs
  - crates/ecom-db/src/schema/declarative.rs
  - crates/ecom-kernel/src/custom_fields.rs
  - crates/ecom-plugin-host/src/imports.rs
  - crates/ecom-plugin-host/src/lifecycle.rs
  - crates/ecom-plugin-host/src/package.rs
  - crates/ecom-plugin-host/src/plugin_data.rs
  - crates/ecom-plugin-host/tests/fixtures/payment-charge/src/lib.rs
  - crates/ecom-plugin-host/tests/host.rs
---

## Decided
- Purge sets `app.store_id` before deleting that store's custom field rows. The custom field tables force row-level security, so a delete in a global transaction with no store set leaves PostgreSQL choice rows behind.
- On PostgreSQL, `add_index` on an existing plugin table runs `CREATE INDEX CONCURRENTLY` outside the migration transaction, then records the migration.

In the code: `crates/ecom-plugin-host/src/lifecycle.rs`, `crates/ecom-plugin-host/src/plugin_data.rs`.
