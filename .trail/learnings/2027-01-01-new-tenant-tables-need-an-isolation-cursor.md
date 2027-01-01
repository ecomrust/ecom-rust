---
title: New tenant tables need an isolation seed row
author: Cursor
date: 2027-01-01
branch: cursor/b2b-schema-22fb
id: l-d0b94f7d
scope: repo
status: active
src: agent
touches:
  - crates/ecom-db/src/entities/mod.rs
  - crates/ecom-db/src/guard.rs
  - crates/ecom-db/src/migrations/mod.rs
  - crates/ecom-db/tests/isolation.rs
---

## Decided
- After adding a tenant table, list it in `TENANT_TABLES` and insert one row per store in `seed_commerce_rows`. The isolation suite asserts store A sees at least one row in every listed table.
- Keep SQLite CHECK constraints in `CREATE TABLE`. `schema::status` skips SQLite because it cannot add a named CHECK without a rebuild.

## Tried and ruled out
- Running `cargo fmt --all` or `cargo fmt -p ecom-db` on this crate: the installed rustfmt rewrote already-applied migrations. Format only the new files, or leave formatting to the existing tree.

## Watch out
- `isolation` tests refuse SQLite. Run them only with `ECOM_TEST_DB=postgres`.
- A catalog assignment CHECK must require exactly one of `customer_group_id` or `company_id`.

In the code:
- `crates/ecom-db/tests/isolation.rs`
- `crates/ecom-db/src/migrations/m20270101_000104_b2b.rs`
- `crates/ecom-db/src/schema/mod.rs` `status`
