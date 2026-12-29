---
title: Outbound webhooks carry only catalogued event resources
author: JeenLabs
date: 2026-12-29
branch: cursor/email-and-webhooks-22fb
id: l-98da47c2
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - crates/domains/ecom-platform/Cargo.toml
  - crates/domains/ecom-platform/src/lib.rs
  - crates/domains/ecom-platform/src/sql.rs
  - crates/domains/ecom-platform/tests/notify.rs
  - crates/ecom-api/src/state.rs
  - crates/ecom-app/src/config.rs
  - crates/ecom-app/src/lib.rs
  - crates/ecom-db/src/entities/mod.rs
  - crates/ecom-db/src/guard.rs
---

## Decided
- Webhooks deliver only events whose resource is listed in `RESOURCES` with a read permission, so internal events such as sessions never leave the server. A new event resource must be added there to be offered.
- The webhook policy and secret keys live in `WebhookRuntime` on `Ports`, because the API and `job_handlers` share only the ports.
- The HMAC key is the UTF-8 bytes of the returned `whsec_` string, which is what receivers store.
- Deliveries claim with `claimed_at` and lock their endpoint first, so a concurrent delete or a second worker cannot send twice.
- `webhooks.allowed_internal_hosts` is refused in production.

## In the code:
- `crates/domains/ecom-platform/src/webhooks.rs`
- `crates/ecom-kernel/src/network.rs`
- `crates/ecom-app/src/config.rs` `webhook_policy`
