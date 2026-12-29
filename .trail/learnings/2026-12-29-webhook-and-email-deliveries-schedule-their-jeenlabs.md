---
title: Webhook and email deliveries schedule their own retries
author: JeenLabs
date: 2026-12-29
branch: cursor/email-and-webhooks-22fb
id: l-216260f6
scope: repo
status: active
src: agent
touches:
  - README.md
  - crates/domains/ecom-inventory/src/admin.rs
  - crates/domains/ecom-orders/src/lib.rs
  - crates/domains/ecom-platform/src/email.rs
  - crates/domains/ecom-platform/src/lib.rs
  - crates/domains/ecom-platform/src/webhooks.rs
  - crates/domains/ecom-platform/tests/notify.rs
  - crates/ecom-api/src/surfaces/admin/fulfillments.rs
  - crates/ecom-api/src/surfaces/admin/webhooks.rs
  - crates/ecom-api/tests/fulfillments.rs
---

## Decided
- Deliveries enqueue their next try in the same transaction that records the outcome, and the job returns success. Relying on the job system's eight tries stranded deliveries whenever waits for a claim or the rate limit used those tries up.
- Each scheduled job carries the delivery's `schedule` number, and only the newest one runs, so the recovery sweep cannot start a second chain.
- `platform.recover_deliveries` requeues any unfinished delivery whose `next_attempt_at` is overdue.
- Webhooks and mail run on their own queues with separate workers, and each endpoint has at most two deliveries in flight.
- Only emails dispatched from events are retried by the platform. Direct `EmailPort::send` callers retry themselves because their secrets are not stored.

## In the code:
- `crates/domains/ecom-platform/src/retry.rs`
- `crates/domains/ecom-platform/src/webhooks.rs` `deliver`
- `crates/domains/ecom-platform/src/email.rs` `dispatch_event`
- `crates/ecom-jobs/src/backend.rs` `queue_of`
