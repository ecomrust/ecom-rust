---
title: SQLite checkout claims the half-open probe on the held cart transaction
author: JeenLabs
date: 2027-01-01
branch: cursor/plugin-failure-policy-22fb
id: l-b2a7bc0a
scope: repo
status: active
src: agent
touches:
  - crates/ecom-plugin-host/src/policy.rs
  - crates/ecom-plugin-host/tests/host.rs
---

## Decided
- After `retry_at`, a SQLite checkout call claims the half-open probe on the cart transaction it already holds. A successful probe restores `enabled`. A failed probe reopens the breaker.
- The probe claim and the later breaker write stay off a second SQLite connection while that cart write is held.

## Tried and ruled out
- Returning `Blocked` for a suspended plugin while SQLite checkout held the cart connection: checkout stayed `plugin_unavailable` after `retry_at`, even though the same call restored `enabled` once the write ended.

In the code: `crates/ecom-plugin-host/src/policy.rs` (`gate_call`, `claim_probe`, `record_failure`).
