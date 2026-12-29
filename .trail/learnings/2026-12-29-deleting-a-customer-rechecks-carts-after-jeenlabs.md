---
title: Deleting a customer rechecks carts after locking the customer
author: JeenLabs
date: 2026-12-29
branch: cursor/customer-accounts-22fb
id: l-ae6d6b71
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-customers/src/lib.rs
  - crates/domains/ecom-identity/src/customer.rs
  - crates/domains/ecom-orders/src/lib.rs
  - crates/ecom-api/src/surfaces/admin/customers.rs
  - crates/ecom-api/src/surfaces/store/mod.rs
  - crates/ecom-api/tests/customers.rs
  - crates/ecom-db/src/migrations/mod.rs
  - crates/ecom-db/tests/migrate_upgrade.rs
  - crates/ecom-kernel/src/ports.rs
---

## Decided
- Associating a cart and deleting a customer both lock carts before the customer. After locking the customer, delete checks for a cart attached in between and retries, so no cart keeps a deleted customer.
- Delete discards abandoned checkout drafts the way cart edits do and refuses only live checkouts. `can_be_deleted` on admin customers uses the same checks.
- A backfill migration on PostgreSQL lifts forced row security inside one DO block, because the migration owner is otherwise bound by it.

## In the code:
- `crates/domains/ecom-customers/src/lib.rs` `delete`, `undeletable`
- `crates/domains/ecom-checkout/src/lib.rs` `associate`, `detach_customer`, `live_checkouts`
- `crates/ecom-db/src/migrations/m20261229_000082_customer_totals_backfill.rs`
