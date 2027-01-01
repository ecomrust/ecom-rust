---
title: Order and shipment emails are sent once per outbox event
author: JeenLabs
date: 2026-12-29
branch: cursor/email-and-webhooks-22fb
id: l-b5975fb3
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - Cargo.toml
  - crates/domains/ecom-fulfillment/src/fulfill.rs
  - crates/domains/ecom-fulfillment/src/lib.rs
  - crates/domains/ecom-fulfillment/tests/delivery/fulfill.rs
  - crates/domains/ecom-orders/src/lib.rs
  - crates/domains/ecom-platform/Cargo.toml
  - crates/domains/ecom-platform/src/lib.rs
  - crates/ecom-api/src/assembly.rs
  - crates/ecom-api/src/surfaces/admin/fulfillments.rs
---

## Decided
- `order.placed` is emitted inside `OrderPort::complete`, which returns early for an already placed order, so every completion path emits it exactly once.
- Email delivery claims its `email_deliveries` row in a short transaction and calls the provider after commit. A failed or abandoned claim can be retaken, and only the claim whose attempt count still matches records the outcome.
- `EmailRequest::secrets` carries reset and download links into the template only, so they never reach the outbox or the delivery log.
- `return.refund_completed` is subscribed before returns exist. Its payload needs `order_id` and may carry `amount`.
- Email delivery calls get the 10 second provider budget because SMTP handshakes often exceed 2 seconds.

## Watch out
- Tests that run `job_handlers` after placing an order need a plugin host that serves `ecom.email:smtp`.
- `fixture_plugins_with_mail` writes mail into a caller-owned `MailSink`.

## In the code:
- `crates/domains/ecom-platform/src/email.rs`
- `crates/domains/ecom-orders/src/lib.rs`
- `crates/ecom-app/src/lib.rs` `job_handlers`
- `plugins/ecom.email/src/lib.rs`
