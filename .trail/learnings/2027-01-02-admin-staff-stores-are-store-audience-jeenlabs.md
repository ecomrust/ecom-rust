---
title: Admin staff stores are store-audience memberships only
author: JeenLabs
date: 2027-01-02
branch: cursor/marketplace-seller-auth-22fb
id: l-bb19a4cc
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-identity/src/sellers.rs
  - crates/domains/ecom-identity/src/sessions.rs
  - crates/domains/ecom-stores/src/lib.rs
  - crates/ecom-api/src/middleware.rs
---

## Decided
- Admin login, `/me`, and Admin tenant resolution treat a store as staff membership only when the user holds a store-audience role. Seller roles on another store do not count.
- Seller owners receive the seller-audience catalog in the API permission loader. Shared scopes such as `read_dashboard` stay out of `SELLER_KEYS`, because that constant is the seller-only key list and store admins must not receive it.
- Marketplace `seller_digital_asset_content_types` accepts `type/subtype` or `family/*` only.

## Tried and ruled out
- Reusing unfiltered `list_user_stores` for Admin: a staff user who is also a seller on another store would see and select that seller-only store.

## In the code
- `crates/domains/ecom-identity/src/sellers.rs`
- `crates/domains/ecom-identity/src/sessions.rs`
- `crates/ecom-api/src/middleware.rs`
- `crates/domains/ecom-stores/src/lib.rs`
