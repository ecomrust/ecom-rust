---
title: Stock levels awaiting a transfer stay until it settles
author: JeenLabs
date: 2026-12-29
branch: cursor/stock-transfers-22fb
id: l-482e1fc4
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-inventory/src/admin.rs
  - crates/domains/ecom-inventory/src/lib.rs
  - crates/domains/ecom-inventory/src/transfers.rs
  - crates/domains/ecom-inventory/tests/ledger.rs
  - crates/ecom-api/src/error.rs
  - crates/ecom-api/tests/inventory.rs
  - crates/ecom-app/src/lib.rs
  - crates/ecom-app/tests/jobs.rs
---

## Decided
- Deleting a stock level is refused while a transfer in flight still owes it units, because a recreated level would start without those units and later receipts would lower incoming too far.
- A transfer line's received and rejected units together must fit in one 32-bit integer, since recount adds them in SQL.

## In the code:
- `crates/domains/ecom-inventory/src/admin.rs` `delete_level`
- `crates/domains/ecom-inventory/src/transfers.rs` `receive`
