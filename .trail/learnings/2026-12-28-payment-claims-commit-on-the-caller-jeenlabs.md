---
title: Payment claims commit on the caller connection before the plugin call
author: JeenLabs
date: 2026-12-28
branch: cursor/checkout-complete-22fb
id: l-8216d25c
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-inventory/src/lib.rs
  - crates/domains/ecom-inventory/src/sql.rs
  - crates/domains/ecom-orders/Cargo.toml
  - crates/domains/ecom-orders/src/lib.rs
  - crates/domains/ecom-payments/Cargo.toml
  - crates/domains/ecom-payments/src/lib.rs
  - crates/ecom-api/Cargo.toml
  - crates/ecom-api/src/error.rs
---

## Decided
- `payments.process` writes `processing` and `operation_sent_at` on the caller's transaction, then `COMMIT`s that same connection before `PluginHost` invoke, then reopens the tenant transaction to record the outcome.
- Opening a second pool connection while the caller still holds one deadlocks SQLite test pools, which keep a single connection.
- Checkout complete therefore passes a write transaction into `PaymentPort::process` and rolls that handle back after process has already committed the claim and outcome.

## Tried and ruled out
- Holding a read transaction around `PaymentPort::process` while process opened its own write transactions: SQLite timed out acquiring a connection.
- A claim probe that opened a second read while invoke ran: the same pool timeout.

## Watch out
- After the raw `COMMIT`, PostgreSQL tenant locals must be set again with `set_config` before recording the outcome.
- Incomplete complete attempts must roll back their preflight transaction, or the next complete cannot acquire a connection.

## In the code:
- `crates/domains/ecom-payments/src/lib.rs`
- `crates/domains/ecom-checkout/src/lib.rs`
