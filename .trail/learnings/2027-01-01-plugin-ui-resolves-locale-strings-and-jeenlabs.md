---
title: Plugin UI resolves locale strings and data writes use domain workflows
author: JeenLabs
date: 2027-01-01
branch: cursor/plugin-authoring-and-management-22fb
id: l-6f1e9676
scope: repo
status: active
src: agent
touches:
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/surfaces/admin/store_plugins.rs
  - crates/ecom-api/tests/store_plugins.rs
  - crates/ecom-kernel/src/plugins.rs
  - crates/ecom-plugin-host/src/lib.rs
  - crates/ecom-plugin-host/src/management.rs
  - plugins/acme.desk/ui/contributions.json
---

## Decided
- GET plugin_ui takes a locale, returns the routes a visible contribution or screen may call, resolves `@key` labels from the package locale file, and sets an ETag over generation, locale, and permissions, because the admin shell caches that response and renders those routes.
- A granted plugin data write runs the domain workflow as the caller, and a write grant also allows the matching read, because the design says write implies read and a plugin screen must not be limited to products, orders, and customers.

## In the code:
- `crates/ecom-plugin-host/src/management.rs` `plugin_ui`
- `crates/ecom-api/src/plugin_data.rs` `run`
- `crates/ecom-api/src/surfaces/admin/store_plugins.rs` `plugin_ui`
