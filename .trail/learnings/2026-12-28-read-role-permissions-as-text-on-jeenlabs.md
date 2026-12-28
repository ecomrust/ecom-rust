---
title: Read role permissions as text on PostgreSQL
author: JeenLabs
date: 2026-12-28
branch: cursor/store-admin-api-22fb
id: l-dee18ef3
scope: repo
status: active
src: agent
touches:
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/middleware.rs
  - crates/ecom-api/src/routing.rs
  - crates/ecom-api/src/surfaces/admin.rs
  - crates/domains/ecom-identity/src/access.rs
---

## Decided
- Load Admin permission keys in `ecom-api` with `r.permissions::text` on PostgreSQL. SeaORM does not decode `roles.permissions` jsonb as `String`, so a limited staff role returned 500 instead of 403.

## Tried and ruled out
- Calling `ecom_identity::access::effective_permissions` from the Admin middleware: `try_get::<String>` on jsonb failed and became `internal_error`.

## In the code:
- `crates/ecom-api/src/middleware.rs` `load_store_permissions`
- `crates/domains/ecom-identity/src/access.rs` `effective_permissions`
