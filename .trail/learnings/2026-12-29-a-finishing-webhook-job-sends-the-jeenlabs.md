---
title: A finishing webhook job sends the next parked deliveries itself
author: JeenLabs
date: 2026-12-29
branch: cursor/customer-accounts-22fb
id: l-ff9a7676
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-platform/src/webhooks.rs
  - crates/domains/ecom-platform/tests/notify.rs
---

## Decided
- The job that finishes a webhook delivery reserves the oldest parked delivery and sends it in the same job, up to 20 deliveries or 30 seconds, before handing off to a new job. Waking each one through the outbox drained a backlog at about two a second.
- The reserved delivery is marked woken with a recovery time, so the sweep replaces it if the job dies.
- A delivery that expires before using its attempts does not count toward disabling its endpoint, because a worker outage would otherwise disable healthy endpoints.
- A new arrival parks behind older parked or woken deliveries of its endpoint so the backlog keeps its order.

## In the code:
- `crates/domains/ecom-platform/src/webhooks.rs` `deliver`, `take_next`, `queued_before`
