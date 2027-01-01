---
title: Document numbers keep the order sequence start of 1001
author: JeenLabs
date: 2026-12-29
branch: cursor/commerce-core-foundation-22fb
id: l-2b36538d
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - crates/domains/ecom-orders/src/lib.rs
  - crates/ecom-kernel/Cargo.toml
  - crates/ecom-kernel/src/lib.rs
  - crates/ecom-kernel/src/permissions.rs
  - crates/ecom-kernel/src/tx.rs
  - crates/ecom-kernel/tests/permissions.rs
  - crates/ecom-kernel/tests/tx.rs
---

## Decided
- `Tx::next_number` starts the `order` key at 1001 so existing `R` numbers stay stable; every other key starts at 1.
- SecretBox copies AES-256-GCM-SIV from idempotency and binds AAD to store id, table, and row id. It is the public secret API; the idempotency module stays private.

## In the code
- `crates/ecom-kernel/src/tx.rs` `Tx::next_number`
- `crates/ecom-kernel/src/secrets.rs` `SecretBox`
- `crates/domains/ecom-orders/src/lib.rs` `create_from_cart`
