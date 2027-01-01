---
title: Session and setup writes take the SQLite write lock before reading
author: JeenLabs
date: 2026-12-29
branch: cursor/admin-session-api-22fb
id: l-382affe1
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - crates/domains/ecom-identity/src/api_keys.rs
  - crates/domains/ecom-identity/src/lib.rs
  - crates/domains/ecom-identity/src/sessions.rs
  - crates/domains/ecom-identity/src/setup.rs
  - crates/domains/ecom-identity/tests/setup.rs
  - crates/domains/ecom-stores/src/lib.rs
  - crates/ecom-api/Cargo.toml
  - crates/ecom-api/src/error.rs
  - crates/ecom-api/src/lib.rs
---

## Decided
- On SQLite, start refresh, logout and setup transactions with a no-op write before any read. SQLite cannot upgrade a transaction that has already read, so concurrent requests would otherwise fail with a busy error.
- On PostgreSQL, lock the session row and only then read the refresh token state, so a waiting refresh sees the rotation or logout that just committed.
- Issue setup tokens under the same setup lock as consumption, because two servers booting together both revoke and insert the single pending token.
- Logout accepts a consumed refresh token: a logout sent alongside a refresh carries the token the refresh just replaced.

## In the code:
- `crates/domains/ecom-identity/src/sessions.rs` `begin_write`, `lock_session`, `logout`
- `crates/domains/ecom-identity/src/setup.rs` `lock_setup`
