---
title: Secret associated data names the column before any secret is stored
author: JeenLabs
date: 2026-12-29
branch: cursor/commerce-core-foundation-22fb
id: l-f13fa266
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-stores/src/lib.rs
  - crates/ecom-api/src/error.rs
  - crates/ecom-api/src/state.rs
  - crates/ecom-api/tests/settings.rs
  - crates/ecom-app/src/secrets.rs
  - crates/ecom-app/tests/secrets.rs
  - crates/ecom-db/src/dialect.rs
  - crates/ecom-kernel/src/secrets.rs
  - crates/ecom-types/src/money.rs
  - crates/ecom-types/tests/money.rs
---

## Decided
- SecretBox associated data is store id, table, column, and row id. The first slice stored no secrets, so adding the column now cannot strand ciphertext.
- `Money::round` returns overflow when half-up rounding leaves the stored maximum, including JPY and KWD.
- Serialize refuses scale above 4 instead of silently rounding an unrounded product.
- Price binds stay in the pricing slice; `bound_money_amount` is tested here and documented as that later call.
- PATCH `/store` checks IANA zone files and a simple email shape, and returns `error.fields`.
- `ServerSettings` builds `SecretBox` from the resolved `secrets.keys`.

## In the code
- `crates/ecom-kernel/src/secrets.rs`
- `crates/ecom-types/src/money.rs`
- `crates/ecom-db/src/dialect.rs` `bound_money_amount`
- `crates/domains/ecom-stores/src/lib.rs` `save_admin_store`
- `crates/ecom-app/src/secrets.rs` `resolve_secrets`
