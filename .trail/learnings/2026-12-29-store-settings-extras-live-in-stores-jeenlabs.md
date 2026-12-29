---
title: Store settings extras live in stores.settings JSON
author: JeenLabs
date: 2026-12-29
branch: cursor/commerce-core-foundation-22fb
id: l-3e23dfee
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-stores/src/lib.rs
  - crates/domains/ecom-stores/src/ports.rs
  - crates/ecom-api/src/error.rs
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/openapi.rs
  - crates/ecom-api/src/surfaces/admin/mod.rs
  - crates/ecom-api/src/surfaces/store/mod.rs
  - crates/ecom-api/tests/openapi.rs
  - crates/ecom-app/src/config.rs
  - crates/ecom-db/src/entities/markets.rs
---

## Decided
- Admin store settings keep extra fields in `stores.settings` (`timezone`, `storefront_url`, `sender_email`, `support_email`, `send_customer_emails`, `reservation_hold_minutes`) because the current stores table has no dedicated columns for them.
- `markets.return_window_days` is a new column with default 30, added in a new migration. Applied migrations stay untouched.
- PATCH `/store` requires `lock_version` and maps a mismatch to 409 `stale_object`.

## In the code
- `crates/domains/ecom-stores/src/lib.rs` `load_admin_store` / `save_admin_store`
- `crates/ecom-db/src/migrations/m20261229_000013_market_return_window.rs`
- `crates/ecom-api/src/surfaces/admin/settings.rs`
