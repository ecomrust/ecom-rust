---
title: Staff JWT uses jsonwebtoken rust_crypto and setup takes a global advisory lock
author: JeenLabs
date: 2026-12-28
branch: cursor/staff-identity-setup-22fb
id: l-77a78865
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-identity/src/lib.rs
  - crates/domains/ecom-identity/src/setup.rs
  - crates/ecom-kernel/src/lib.rs
  - Cargo.toml
  - crates/ecom-db/src/migrations/m20261228_000006_identity.rs
---

## Decided
- Pin `jsonwebtoken` 12.0.0 with `default-features = false` and `rust_crypto` only. Enabling default features pulls `aws_lc_rs`, which this workspace forbids.
- First-run setup takes `pg_advisory_xact_lock(8811006)` on PostgreSQL so only one first user wins. A second consume returns `setup_unavailable`.
- Global identity tables (`users`, `sessions`, `refresh_tokens`, `setup_tokens`) have no RLS. `roles`, `role_assignments`, and `api_keys` ENABLE and FORCE RLS.

## Tried and ruled out
- Using `ed25519-dalek` PKCS8 helpers from identity: dalek 3 gates `EncodePrivateKey` behind `alloc`, and a hand-built PKCS8 prefix plus raw public key bytes is enough for jsonwebtoken DER APIs.

## In the code:
- `Cargo.toml` jsonwebtoken features
- `crates/domains/ecom-identity/src/setup.rs` advisory lock
- `crates/ecom-db/src/migrations/m20261228_000006_identity.rs`
