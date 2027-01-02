---
title: Buyer cart rights need role permissions as text
author: JeenLabs
date: 2027-01-01
branch: cursor/company-memberships-22fb
id: l-fa8a7a0d
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-checkout/src/purchase.rs
  - crates/domains/ecom-customers/src/companies.rs
  - crates/ecom-api/src/error.rs
  - crates/ecom-api/src/surfaces/admin/companies.rs
  - crates/ecom-api/src/surfaces/store/mod.rs
  - crates/ecom-api/tests/companies.rs
  - crates/ecom-kernel/src/ports.rs
---

## Decided
- Read company role `permissions` as text on PostgreSQL, the same way Admin middleware does. A jsonb read as `String` fails and looks like `[]`, so a Buyer cannot buy.
- When a signed-in cart still names a company the customer can no longer buy for, checkout stays blocked until the company is changed or cleared, and catalog prices drop that company.
- A company move measures height from the moved node and its descendants only. A root detach sets `parent_id`, `kind`, `depth`, and `root_id` in one update, because the companies CHECK rejects a parent-null row that is still depth 2.
- Accept refuses an invitation whose `expires_at` is past. `PATCH` with `parent_id: null` detaches; a missing `parent_id` leaves the parent unchanged.

## Tried and ruled out
- Reading `roles.permissions` as `String`: PostgreSQL jsonb failed and Buyer membership looked empty.
- Measuring move height from the whole tree: a shallow leaf was refused whenever a sibling branch was deeper.
- Setting `parent_id` null before depth and `root_id`: SQLite returned 500 on the root CHECK.

## In the code
- `crates/domains/ecom-customers/src/companies.rs` `memberships`, `subtree_max_depth`, `accept_invitation`, `rewrite_move_root`
- `crates/domains/ecom-checkout/src/lib.rs` `price_company`, `settle_company`
- `crates/ecom-api/src/surfaces/admin/companies.rs` `CompanyBody.parent_id`
