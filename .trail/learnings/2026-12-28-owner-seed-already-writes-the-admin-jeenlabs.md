---
title: Owner seed already writes the admin key catalog
author: JeenLabs
date: 2026-12-28
branch: cursor/commerce-ports-22fb
id: l-e20f6daf
scope: repo
status: active
src: agent
touches:
  - crates/ecom-kernel/src/permissions.rs
  - crates/ecom-kernel/tests/ports_registry.rs
  - crates/domains/ecom-identity/src/setup.rs
---

## Decided
- Catalog, category, media, and order keys belong on `FOUNDATION_ADMIN_KEYS`. Owner authorization uses `admin_role_permissions()`, which reads that list.
- Fresh setup already serializes `FOUNDATION_ADMIN_KEYS` onto the owner role, so extending the constant is enough for the re-seed path.
- `catalog_contains` accepts a `write_*` key only when that key is in the catalog, and still rejects unknown keys.

## Tried and ruled out
- Editing the setup insert separately from the kernel catalog: the insert already reads the constant, so a second list would drift.

## In the code
- `crates/ecom-kernel/src/permissions.rs`
- `crates/domains/ecom-identity/src/setup.rs`
- `crates/ecom-kernel/tests/ports_registry.rs`
