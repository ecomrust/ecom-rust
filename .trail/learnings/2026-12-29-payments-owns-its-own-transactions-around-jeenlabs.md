---
title: Payments owns its own transactions around the provider call
author: JeenLabs
date: 2026-12-29
branch: cursor/checkout-complete-22fb
id: l-c2bde0b4
scope: repo
status: active
replaces: l-8216d25c
src: agent
touches:
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-payments/Cargo.toml
  - crates/domains/ecom-payments/src/lib.rs
  - crates/domains/ecom-payments/tests/checkout_complete.rs
  - crates/ecom-kernel/src/ports.rs
  - crates/ecom-kernel/tests/ports_registry.rs
---

## Decided
- `PaymentPort::process` takes a `&TenantContext`, and `Payments` keeps the `Db` it is built with. It claims the payment in a transaction it owns, commits and releases that connection, calls `PluginHost`, then records the outcome in a new transaction. Nothing is checked out while the provider runs.
- Tests of the claim probe now read the committed `processing` row through the same pool from inside the provider call, on SQLite and PostgreSQL.

## Tried and ruled out
- Sending a raw `COMMIT` on a borrowed `&mut Tx`: the handle still pinned its pooled connection for the whole provider call. On SQLite, which has one pooled connection, all other database work waited and the plugin host could deadlock on its own reload. A borrowed `Tx` cannot release it because `Tx::commit` consumes the value.
- Opening a second pool connection while the caller still held one: SQLite timed out acquiring a connection.

## Watch out
- Callers must commit or roll back their own transaction before calling `PaymentPort::process`.
- The claim update is scoped to the owner id, so a payment that moved off a discarded draft cannot be claimed by a stale caller.
- sqlx hands a committed connection back to the pool on a spawned task, so a pool-idle assertion should poll briefly.

## In the code:
- `crates/ecom-kernel/src/ports.rs`
- `crates/domains/ecom-payments/src/lib.rs`
- `crates/domains/ecom-checkout/src/lib.rs`
- `crates/domains/ecom-payments/tests/checkout_complete.rs`
