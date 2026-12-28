---
title: Idempotent response bodies use a process secrets key until AppState carries one
author: JeenLabs
date: 2026-12-28
branch: cursor/channel-idempotency-22fb
id: l-69800f14
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - Cargo.toml
  - crates/ecom-api/Cargo.toml
  - crates/ecom-api/src/error.rs
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/middleware.rs
  - crates/ecom-api/src/routing.rs
  - crates/ecom-api/src/surfaces/store.rs
  - crates/ecom-db/src/entities/mod.rs
  - crates/ecom-db/src/migrations/mod.rs
---

## Decided
- Encrypt stored idempotent response bodies with `aes-gcm-siv` 0.12.1. The key comes from the first `ECOM_SECRETS__KEYS` entry when that env var is set. Otherwise the process generates one key and keeps it for replay within that process.
## Tried and ruled out
- Reading a secrets field from `AppState`: the API state only holds the database and auth keys, and adding config wiring was outside this change.
## In the code:
- `crates/ecom-api/src/idempotency/mod.rs` `secret_key`
