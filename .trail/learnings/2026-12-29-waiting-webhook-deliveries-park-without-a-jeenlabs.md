---
title: Waiting webhook deliveries park without a job
author: JeenLabs
date: 2026-12-29
branch: cursor/email-and-webhooks-22fb
id: l-c19a43c3
scope: repo
status: active
src: agent
touches:
  - README.md
  - crates/domains/ecom-platform/src/email.rs
  - crates/domains/ecom-platform/src/retry.rs
  - crates/domains/ecom-platform/src/webhooks.rs
  - crates/domains/ecom-platform/tests/notify.rs
  - crates/ecom-app/src/lib.rs
  - crates/ecom-db/src/entities/email_deliveries.rs
  - crates/ecom-db/src/entities/webhook_deliveries.rs
  - crates/ecom-db/src/migrations/mod.rs
---

## Decided
- A delivery that finds its endpoint full or rate limited is parked with no job. The delivery that finishes wakes the oldest parked ones into free slots, and the recovery sweep does the same after a crash. Requeueing each waiter flooded the outbox.
- A woken delivery is marked `parked = 2` until it is claimed, so repeated sweeps do not wake more than fit.
- Each recovery of the same delivery doubles the grace period, so a backed-up queue is not refilled with replacements.
- Errors before sending count as attempts, and unfinished deliveries older than a day are given up.

## In the code:
- `crates/domains/ecom-platform/src/webhooks.rs` `park`, `wake`
- `crates/domains/ecom-platform/src/retry.rs`
- `crates/domains/ecom-platform/src/email.rs` `count_failure`
