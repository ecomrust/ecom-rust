---
title: SQLite pool connections need a busy timeout
author: JeenLabs
date: 2026-12-30
branch: cursor/returns-22fb
id: l-26686836
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - crates/domains/ecom-fulfillment/Cargo.toml
  - crates/domains/ecom-fulfillment/src/lib.rs
  - crates/domains/ecom-fulfillment/tests/delivery.rs
  - crates/domains/ecom-inventory/src/lib.rs
  - crates/domains/ecom-inventory/src/ship.rs
  - crates/domains/ecom-payments/src/lifecycle.rs
  - crates/domains/ecom-pricing/src/lib.rs
  - crates/domains/ecom-pricing/src/stored_value.rs
  - crates/domains/ecom-pricing/src/tax.rs
---

## Decided
- Apply SQLite `busy_timeout`, WAL, foreign keys, and synchronous on every pooled connection through `ConnectOptions`. Running the pragmas once after `Database::connect` only covers the first connection, so a later connection fails immediately with "database is locked" when creating an API key under load.
## In the code:
- `crates/ecom-db/src/pool.rs` `connect`
