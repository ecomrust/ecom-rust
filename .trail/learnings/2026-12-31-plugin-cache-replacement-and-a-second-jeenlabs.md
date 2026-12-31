---
title: Plugin cache replacement and a second activation keep the previous version standby
author: JeenLabs
date: 2026-12-31
branch: cursor/plugin-tables-and-fields-22fb
id: l-42b69763
scope: repo
status: active
src: agent
touches:
  - crates/ecom-api/src/surfaces/admin/catalog.rs
  - crates/ecom-api/src/surfaces/store/mod.rs
  - crates/ecom-db/src/migrations/m20261231_000102_plugin_data.rs
  - crates/ecom-db/src/schema/declarative.rs
  - crates/ecom-kernel/src/custom_fields.rs
  - crates/ecom-plugin-host/src/imports.rs
  - crates/ecom-plugin-host/src/lifecycle.rs
  - crates/ecom-plugin-host/src/package.rs
  - crates/ecom-plugin-host/src/plugin_data.rs
  - crates/ecom-plugin-host/tests/fixtures/payment-charge/src/lib.rs
---

## Decided
- Persist replaces the cached `migrations` directory. A leftover file from an earlier package made `publish_db_active` refuse the installed package because the cache no longer matched the verified migrations.
- Bundled reload applies migrations and then activates. A version that is already active is not activated again. A second activation retired the previous standby version during concurrent `reload_installed`.
- `storage.batch` reads the plugin schema before opening the tenant transaction. SQLite holds one pooled connection for that transaction, and a second checkout times out.

In the code: `crates/ecom-plugin-host/src/lifecycle.rs`, `crates/ecom-plugin-host/src/imports.rs`.
