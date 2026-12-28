---
title: Store product reads hide unpublished and unpriced products
author: JeenLabs
date: 2026-12-28
branch: cursor/catalog-product-slice-22fb
id: l-62e47307
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - crates/domains/ecom-catalog/Cargo.toml
  - crates/domains/ecom-catalog/src/lib.rs
  - crates/domains/ecom-identity/Cargo.toml
  - crates/domains/ecom-identity/src/setup.rs
  - crates/domains/ecom-inventory/Cargo.toml
  - crates/domains/ecom-inventory/src/lib.rs
  - crates/domains/ecom-pricing/Cargo.toml
  - crates/domains/ecom-pricing/src/lib.rs
  - crates/domains/ecom-stores/Cargo.toml
---

## Decided
- Admin catalog writes stay on a tenant transaction and call catalog workflows. Those workflows reach pricing, inventory, and publication through kernel ports.
- Setup seeds the default stock location named for the store through the inventory crate, matching the existing setup call into stores.
- Store GET returns 404 unless the product is active, published on the request channel, and has a base price. An unpriced live variant is not purchasable.
- Local file upload parses the already-buffered multipart body. The axum multipart feature is not enabled because it pulls `multer`, which is not in the lockfile.

## Tried and ruled out
- Decoding Postgres UUID columns as strings: SeaORM returns native UUID values, and product create then failed with a type mismatch.

## In the code
- `crates/domains/ecom-catalog/src/lib.rs`
- `crates/ecom-kernel/src/files.rs`
- `crates/domains/ecom-identity/src/setup.rs`
- `crates/ecom-api/src/surfaces/admin/catalog.rs`
