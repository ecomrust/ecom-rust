---
title: Read PostgreSQL SUM results as 64-bit integers
author: JeenLabs
date: 2026-12-30
branch: cursor/returns-22fb
id: l-c6f96d99
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - crates/domains/ecom-fulfillment/Cargo.toml
  - crates/domains/ecom-fulfillment/src/lib.rs
  - crates/domains/ecom-fulfillment/src/sql.rs
  - crates/domains/ecom-fulfillment/tests/delivery.rs
  - crates/domains/ecom-inventory/src/lib.rs
  - crates/domains/ecom-inventory/src/ship.rs
  - crates/domains/ecom-payments/src/lifecycle.rs
  - crates/domains/ecom-pricing/src/lib.rs
  - crates/domains/ecom-pricing/src/stored_value.rs
---

PostgreSQL returns SUM as INT8. Decoding that column as i32 fails with a type mismatch, which showed up as an internal error on return create and receive. CAST(... AS INTEGER) did not make every SUM column decode as i32, so the integer reader accepts i64 and narrows it.

In the code:
- crates/domains/ecom-fulfillment/src/sql.rs int
- crates/domains/ecom-fulfillment/src/returns.rs returnable and receive
