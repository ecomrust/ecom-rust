---
title: Store company reads need a buying membership
author: Cursor
date: 2027-01-01
branch: cursor/company-memberships-22fb
id: l-c63a0a8c
scope: repo
status: active
replaces: l-8e13efb2
src: agent
touches:
  - Cargo.lock
  - crates/domains/ecom-checkout/src/delivery.rs
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-checkout/src/sql.rs
  - crates/domains/ecom-customers/Cargo.toml
  - crates/domains/ecom-customers/src/lib.rs
  - crates/domains/ecom-customers/src/sql.rs
  - crates/domains/ecom-pricing/src/lib.rs
  - crates/ecom-api/src/assembly.rs
  - crates/ecom-api/src/error.rs
---

## Decided
- A Store `company_id` query is accepted only when the signed-in customer can buy for that company. A guest, a customer without a buying membership, or a missing company port still gets 404, so another company's catalog price is not leaked.
- A cart takes an explicit company the customer may buy for, or the customer's only buying membership after associate. Several buying memberships leave the cart unresolved.
- Exemption reason listing is a read. Seed default reasons on a write such as certificate create, not on GET, because a PostgreSQL read transaction refuses writes.

## Tried and ruled out
- Seeding default exemption reasons during `GET /tax_exemption_reasons`: SQLite allowed the write, PostgreSQL returned 500.

## In the code
- `crates/ecom-api/src/surfaces/store/mod.rs` `store_buyer`
- `crates/domains/ecom-checkout/src/lib.rs` `apply_company`
- `crates/domains/ecom-pricing/src/exemptions.rs` `list_reasons`, `create_certificate`
