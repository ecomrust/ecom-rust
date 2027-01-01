---
title: List price upserts need a unique live key
author: JeenLabs
date: 2027-01-01
branch: cursor/b2b-admin-apis-22fb
id: l-3257ed02
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - crates/domains/ecom-customers/src/csv.rs
  - crates/domains/ecom-customers/src/groups.rs
  - crates/domains/ecom-customers/src/lib.rs
  - crates/domains/ecom-pricing/src/lib.rs
  - crates/domains/ecom-pricing/src/lists.rs
  - crates/domains/ecom-pricing/src/sql.rs
  - crates/domains/ecom-pricing/tests/prices.rs
  - crates/domains/ecom-stores/Cargo.toml
  - crates/domains/ecom-stores/src/catalogs.rs
---

## Decided
- Live list prices are unique on `(store_id, price_list_id, variant_id, currency, min_quantity)`. The upsert uses that conflict target so concurrent Admin writes leave one row.
- A null or empty list amount clears that break. A ladder holds at most 10 priced breaks, and amounts never rise with quantity.
- Catalog activate requires an assignment. Channels have no `default_catalog_id`, so a live channel default cannot satisfy that guard yet.
- `GET /customers?filter[customer_group_id][eq]` lists group members. Bulk membership accepts `{ids, customer_group_ids}`.

## Tried and ruled out
- Selecting a list price and then inserting it: PostgreSQL writers do not take the SQLite write lock, and eight concurrent upserts left duplicate live rows.

## Watch out
- The unique index is a new migration. Applied migrations stay unchanged. Duplicate live list prices are soft-deleted before the index is created.

In the code:
- `crates/ecom-db/src/migrations/m20270102_000107_list_price_unique.rs`
- `crates/domains/ecom-pricing/src/lib.rs` `upsert_list_price`
- `crates/domains/ecom-stores/src/catalogs.rs` `set_status`
- `crates/domains/ecom-customers/src/lib.rs` `list`
