---
title: Option removal and variant attachment serialize on the option type
author: JeenLabs
date: 2026-12-29
branch: cursor/catalog-editing-api-22fb
id: l-b6468dd0
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-catalog/src/browse.rs
  - crates/domains/ecom-catalog/src/lib.rs
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/openapi.rs
  - crates/ecom-api/src/surfaces/admin/catalog.rs
  - crates/ecom-api/src/surfaces/store/mod.rs
  - crates/ecom-api/tests/catalog_gaps.rs
  - crates/ecom-db/src/dialect.rs
---

## Decided
- Soft-deleting a product also soft-deletes its variants but keeps stock levels, so canceling an older order can still release its allocation.
- Option type edits take `FOR UPDATE` on the option type, and variant attachment takes `FOR SHARE` on it. `variant_option_values` has no foreign key to `option_values`, so this lock is what stops a removed value from being attached.

## In the code:
- `crates/domains/ecom-catalog/src/lib.rs` `destroy_product`, `update_option_type`, `attach_option`
