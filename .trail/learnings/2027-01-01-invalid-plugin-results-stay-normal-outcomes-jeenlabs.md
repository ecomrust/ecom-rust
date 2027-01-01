---
title: Invalid plugin results stay normal outcomes
author: JeenLabs
date: 2027-01-01
branch: cursor/plugin-failure-policy-22fb
id: l-143bd775
scope: repo
status: active
src: agent
touches:
  - crates/ecom-app/src/config.rs
  - crates/ecom-app/src/lib.rs
  - crates/ecom-app/src/secrets.rs
  - crates/ecom-cli/src/lib.rs
  - crates/ecom-db/src/migrations/m20261228_000002_tenant_stores.rs
  - crates/ecom-db/src/migrations/m20261228_000003_money_probe.rs
  - crates/ecom-db/src/migrations/m20261228_000004_outbox.rs
  - crates/ecom-db/src/migrations/m20261228_000005_claim_outbox.rs
  - crates/ecom-db/src/migrations/m20261228_000006_identity.rs
  - crates/ecom-db/src/migrations/m20261229_000055_payment_references.rs
---

## Decided
- A guest `invalid` or `refused` result is a normal outcome. The host does not apply skip, fallback, or retry to it, and it does not count toward the store breaker.
- Money-moving payment calls always use `fail`, and an `ambiguous` trap or timeout stays `ambiguous`.
- The per-store breaker opens after five consecutive failures and suspends that store plugin. Bundled default providers stay enabled.
- Cached provider unit tests use an unmigrated pool, so a missing `store_plugins` table is treated as no store row.

## In the code:
- `crates/ecom-plugin-host/src/policy.rs`
- `crates/ecom-plugin-host/src/lib.rs`
- `crates/ecom-plugin-host/src/extensions.rs`
- `crates/ecom-plugin-host/src/runtime.rs`
