---
title: SQLite table rebuild must rename quoted CREATE TABLE without matching a temp prefix
author: Cursor
date: 2027-01-02
branch: cursor/marketplace-schema-22fb
id: l-6a06ed55
scope: repo
status: active
src: agent
touches:
  - crates/ecom-db/src/entities/mod.rs
  - crates/ecom-db/src/entities/orders.rs
  - crates/ecom-db/src/entities/roles.rs
  - crates/ecom-db/src/guard.rs
  - crates/ecom-db/src/migrations/mod.rs
  - crates/ecom-db/tests/isolation.rs
---

## Decided
- Rebuild SQLite tables by copying `sqlite_master` SQL. After a rebuild, SQLite stores the name as `CREATE TABLE "products"`. Rename only that exact quoted or bare name to the temp table. A second replace of the bare name rewrites `products__marketplace` into `products__marketplace__marketplace`, and the insert then fails with "no such table".

## Tried and ruled out
- Replacing both the quoted and bare `CREATE TABLE` names in one pass: the bare replace also matches the temp name that already contains the original table name.

## Watch out
- Do not run rustfmt across `crates/ecom-db/src/migrations/`. It reorders imports in already-applied migrations and changes the migration stamp.

In the code:
- `crates/ecom-db/src/migrations/m20270102_000109_marketplace_links.rs`
