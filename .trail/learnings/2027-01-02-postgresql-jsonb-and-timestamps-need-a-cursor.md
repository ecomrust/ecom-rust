---
title: PostgreSQL jsonb and timestamps need a text-or-json read
author: Cursor
date: 2027-01-02
branch: cursor/marketplace-onboarding-22fb
id: l-bbd54556
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - Cargo.toml
  - crates/domains/ecom-catalog/src/lib.rs
  - crates/domains/ecom-customers/src/addresses.rs
  - crates/domains/ecom-customers/src/lib.rs
  - crates/domains/ecom-fulfillment/src/lib.rs
  - crates/domains/ecom-identity/src/sellers.rs
  - crates/domains/ecom-inventory/src/lib.rs
  - crates/ecom-api/Cargo.toml
  - crates/ecom-api/src/assembly.rs
---

## Decided
- Marketplace reads `seller_requirements.config` and seller timestamps through a helper that accepts either text or JSON. PostgreSQL stores those columns as jsonb and timestamptz, and SeaORM will not decode them as `String`.
- Seller create and delete call inventory, catalog, customer, and fulfillment port methods. Those methods were still the trait defaults, so the owning crates now implement seller default locations, seller release, seller address save, and seller delivery checks.

## Tried and ruled out
- Reading `config` as `String` on both dialects: SQLite passed and PostgreSQL failed with a jsonb decode error.

## Watch out
- `rustfmt` on `ecom-api/src/lib.rs` formats the whole API crate because it follows `mod` items. Format only the files that changed.

## In the code
- `crates/domains/ecom-marketplace/src/sql.rs` `textish`
- `crates/domains/ecom-inventory/src/lib.rs` seller location helpers
- `crates/ecom-api/src/assembly.rs` `enable_marketplace`
