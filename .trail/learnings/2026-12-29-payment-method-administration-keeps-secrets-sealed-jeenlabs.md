---
title: Payment method administration keeps secrets sealed and outlives deletion
author: JeenLabs
date: 2026-12-29
branch: cursor/stripe-plugin-22fb
id: l-38a99f45
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-payments/src/lib.rs
  - crates/domains/ecom-payments/src/sessions.rs
  - crates/ecom-api/src/error.rs
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/openapi.rs
  - crates/ecom-api/src/surfaces/admin/payments.rs
  - crates/ecom-api/src/surfaces/store/mod.rs
  - crates/ecom-api/tests/hosted/mod.rs
  - crates/ecom-api/tests/payments.rs
  - crates/ecom-api/tests/routes.rs
---

## Decided
- Admin `/payment_methods` takes provider secrets in a `secrets` object and returns them masked. Blank or masked values on update keep the stored secret.
- Deleting a method is a soft delete that keeps its secrets and webhook endpoint, so later refunds of its payments still reach the provider.
- Opening a session or cart payment takes a share lock on the method, so it cannot race a deletion.
## In the code:
- `crates/domains/ecom-payments/src/methods.rs`
- `crates/ecom-api/src/surfaces/admin/payments.rs`
