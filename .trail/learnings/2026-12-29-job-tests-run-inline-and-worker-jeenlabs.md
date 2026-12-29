---
title: Job tests run inline and worker retries are queued as new tasks
author: JeenLabs
date: 2026-12-29
branch: cursor/outbox-relay-workers-22fb
id: l-396f5d4f
scope: repo
status: active
src: agent
touches:
  - crates/ecom-app/src/config.rs
  - crates/ecom-app/src/lib.rs
  - crates/ecom-app/tests/jobs.rs
  - crates/ecom-jobs/src/lib.rs
  - crates/ecom-jobs/src/workers.rs
  - crates/ecom-jobs/tests/lease.rs
  - crates/ecom-jobs/src/backend.rs
  - crates/ecom-jobs/src/relay.rs
---

## Decided
- `Jobs::run_once` runs due outbox rows and schedules inline without the apalis tables. Domain tests use `TestDb`, which only migrates the schema, so an inline runner needs no extra setup.
- Failed worker jobs are queued again as a delayed task with a new key. The SQLite apalis backend ignores retry delays, so a failed task would otherwise rerun at once.
- Queue pushes carry the dedupe key as the apalis idempotency key and record `job_dedupes` afterwards. Recording first would lose the job if the process died before queueing.
- Each outbox lease gets its own token in `claimed_by`, and finishing requires that token, so a worker whose lease expired cannot finish the newer lease.
- `jobs.enabled` stays off by default. The `ecom server` process tests start on `TestDb` databases without apalis tables, and ordinary tests must not start background workers.

## Watch out
- New schedules are due immediately, so the first `run_once` runs every registered scheduled handler.
- Handlers for scheduled jobs must take the store from `JobCtx::tenant`.

## In the code:
- `crates/ecom-jobs/src/workers.rs`
- `crates/ecom-jobs/src/backend.rs`
- `crates/ecom-jobs/src/relay.rs`
- `crates/ecom-jobs/src/schedules.rs`
- `crates/ecom-app/src/lib.rs` `job_handlers`, `start_jobs`
