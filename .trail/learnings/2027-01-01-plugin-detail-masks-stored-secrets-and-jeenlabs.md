---
title: Plugin detail masks stored secrets and data reads return the core record
author: JeenLabs
date: 2027-01-01
branch: cursor/plugin-authoring-and-management-22fb
id: l-6dd1bbeb
scope: repo
status: active
src: agent
touches:
  - crates/ecom-api/src/surfaces/admin/store_plugins.rs
  - crates/ecom-api/tests/store_plugins.rs
  - crates/ecom-plugin-host/src/management.rs
  - crates/ecom-plugin-host/src/manifest.rs
---

## Decided
- Plugin detail returns the manifest config schema, declared secret keys, and internal keys, and replaces a stored secret with a mask, because the admin form must not receive the secret value.
- After the plugin data grant and the caller permission pass, `/plugin_ui/{plugin}/data` reads products, orders, and customers through the existing domain functions, because a granted call has to return the record the declarative screen asked for.

## In the code:
- `crates/ecom-plugin-host/src/management.rs` `plugin_view` and `plugin_ui_data`
- `crates/ecom-api/src/surfaces/admin/store_plugins.rs` `read_plugin_data` and `store_secrets`
