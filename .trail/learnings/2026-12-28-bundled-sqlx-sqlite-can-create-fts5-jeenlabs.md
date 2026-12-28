---
title: Bundled sqlx SQLite can create FTS5 search tables
author: JeenLabs
date: 2026-12-28
branch: cursor/commerce-schema-22fb
id: l-c16fa0d8
scope: repo
status: active
src: agent
touches:
  - crates/ecom-db/src/entities/categories.rs
  - crates/ecom-db/src/entities/category_paths.rs
  - crates/ecom-db/src/entities/category_publications.rs
  - crates/ecom-db/src/entities/files.rs
  - crates/ecom-db/src/entities/media_items.rs
  - crates/ecom-db/src/entities/mod.rs
  - crates/ecom-db/src/entities/option_types.rs
  - crates/ecom-db/src/entities/option_values.rs
  - crates/ecom-db/src/entities/prices.rs
  - crates/ecom-db/src/entities/product_categories.rs
---

## Decided
- Create `search_documents_fts` with `CREATE VIRTUAL TABLE ... USING fts5` during the catalog migration. The workspace sqlx SQLite build on this machine accepts FTS5, so the dual-dialect migrate test can assert the virtual table exists.

## Tried and ruled out
- Leaving SQLite search as a later dialect probe: `migrate_commerce` applied the catalog migration on both SQLite and PostgreSQL, including the FTS5 table.

## In the code:
- `crates/ecom-db/src/migrations/m20261228_000010_commerce_catalog.rs`
- `crates/ecom-db/tests/migrate_commerce.rs`
