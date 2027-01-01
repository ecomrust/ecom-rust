---
title: Inbound payment webhooks settle in the transaction that records the event
author: JeenLabs
date: 2026-12-29
branch: cursor/payment-sessions-22fb
id: l-51b9554a
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-payments/src/lib.rs
  - crates/domains/ecom-payments/src/lifecycle.rs
  - crates/ecom-api/src/error.rs
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/middleware.rs
  - crates/ecom-api/src/surfaces.rs
  - crates/ecom-app/src/lib.rs
  - crates/ecom-kernel/src/ports.rs
---

## Decided
- `POST /api/v1/webhooks/{endpoint}` resolves the store through `resolve_webhook_target`, has the provider parse the raw body outside any transaction, and records the event id in `plugin_inbound_webhooks` in the same transaction that settles the session. A duplicate event id therefore cannot settle twice.
- Completing the paid cart runs after that commit. `payments.handle_webhook` is queued in the settling transaction, so a stopped request still finishes checkout.
- Unknown endpoints are limited per client address and known ones per endpoint id.
## In the code:
- `crates/domains/ecom-payments/src/webhooks.rs`
- `crates/ecom-api/src/surfaces/webhooks.rs`
- `crates/ecom-db/src/system.rs` `resolve_webhook_target`
