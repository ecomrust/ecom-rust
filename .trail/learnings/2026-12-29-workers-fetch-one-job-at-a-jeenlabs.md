---
title: Workers fetch one job at a time and cap jobs recovered after crashes
author: JeenLabs
date: 2026-12-29
branch: cursor/outbox-relay-workers-22fb
id: l-e2a63370
scope: repo
status: active
src: agent
touches:
  - crates/ecom-db/src/migrations/m20261229_000014_lease_outbox.rs
  - crates/ecom-jobs/Cargo.toml
  - crates/ecom-jobs/src/backend.rs
  - crates/ecom-jobs/src/relay.rs
  - crates/ecom-jobs/src/schedules.rs
  - crates/ecom-jobs/src/workers.rs
  - crates/ecom-jobs/tests/lease.rs
---

## Decided
- Both apalis storage configs use `batch_size(1)`. With larger batches, jobs waiting for a free slot stall the worker heartbeat and result writes, so another server can take over running jobs.
- `execute` aborts a job once apalis's own attempt count passes 8. apalis requeues jobs of dead workers without checking `max_attempts`, so a job that crashes the process would otherwise loop forever.
- Outbox pruning also deletes finished queue rows, keeping them at least 7 days so queue idempotency keys outlive `job_dedupes`. It skips the queue when its tables are absent, because inline test runners have none.
- `Jobs::run_once` returns the first handler failure after draining and marks `Fatal` rows failed at once, so later handler tests cannot pass while a handler fails.
- The SQLite lease subquery starts with `status IN ('pending', 'claimed')` so SQLite can use the partial relay index.

## Watch out
- A schedule runs once per cron time. To rerun one in a test, move `job_schedules.next_run_at` back to now.

## In the code:
- `crates/ecom-jobs/src/backend.rs`
- `crates/ecom-jobs/src/workers.rs` `run_once`, `Runner::execute`
- `crates/ecom-jobs/src/relay.rs`
- `crates/ecom-jobs/src/schedules.rs` `prune_outbox`
