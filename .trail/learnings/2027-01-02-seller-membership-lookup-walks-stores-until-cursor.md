---
title: Seller membership lookup walks stores until a definer function exists
author: Cursor
date: 2027-01-02
branch: cursor/marketplace-seller-auth-22fb
id: l-43bcbc6a
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-identity/src/credentials.rs
  - crates/domains/ecom-identity/src/lib.rs
  - crates/domains/ecom-identity/src/sessions.rs
  - crates/domains/ecom-identity/src/tenant_sql.rs
  - crates/domains/ecom-stores/src/lib.rs
  - crates/ecom-api/src/error.rs
  - crates/ecom-api/src/idempotency/mod.rs
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/middleware.rs
  - crates/ecom-api/src/openapi.rs
---

## Decided
- Seller login, refresh, and `X-Ecom-Seller-Id` resolve memberships by listing assignment store ids, then reading seller roles inside each tenant. PostgreSQL `role_assignments` is under FORCE RLS, and this slice does not add a `list_user_sellers` definer function.
- Seller invitation lookup walks live store ids and reads `invitations` in each tenant for the same reason.
- Membership reads run before the SQLite session write lock. A tenant read opened while that lock is held waits on itself.

## Tried and ruled out
- Calling `list_user_stores` and treating every returned store as a staff store: that lookup does not filter role audience, so a seller-only user would pass admin login.

## In the code
- `crates/domains/ecom-identity/src/sellers.rs`
- `crates/domains/ecom-identity/src/sessions.rs`
- `crates/ecom-api/src/middleware.rs`
