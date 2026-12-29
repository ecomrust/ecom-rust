---
title: Idempotent response bodies use the secrets keys on AppState
author: JeenLabs
date: 2026-12-29
branch: cursor/admin-session-api-22fb
id: l-99fc09fc
scope: repo
status: active
replaces: l-69800f14
src: agent
touches:
  - Cargo.lock
  - crates/domains/ecom-identity/src/credentials.rs
  - crates/domains/ecom-identity/src/lib.rs
  - crates/domains/ecom-identity/src/tokens.rs
  - crates/domains/ecom-stores/src/lib.rs
  - crates/ecom-api/src/idempotency/mod.rs
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/middleware.rs
  - crates/ecom-api/src/openapi.rs
  - crates/ecom-api/src/routing.rs
---

## Decided
- Encrypt stored idempotent response bodies with the first secrets key on `AppState` and try the remaining keys on decrypt. Responses then survive a restart and a key rotation.
- Constructors that take only `AuthKeys` derive a stable key from the pepper with a domain-separated HMAC, so two states sharing keys can replay each other's bodies.

## In the code:
- `crates/ecom-api/src/idempotency/mod.rs` `encrypt`, `decrypt`
- `crates/ecom-api/src/state.rs` `ServerSettings`
- `crates/ecom-app/src/secrets.rs` `resolve_secrets`
