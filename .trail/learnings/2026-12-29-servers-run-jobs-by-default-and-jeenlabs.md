---
title: Servers run jobs by default and job tests run inline
author: JeenLabs
date: 2026-12-29
branch: cursor/outbox-relay-workers-22fb
id: l-cccf47ce
scope: repo
status: active
replaces: l-396f5d4f
src: agent
touches:
  - README.md
  - crates/ecom-app/src/config.rs
  - crates/ecom-app/tests/jobs.rs
  - crates/ecom/tests/app_role.rs
  - crates/ecom/tests/bootstrap.rs
  - crates/ecom-jobs/src/workers.rs
  - crates/ecom-jobs/src/backend.rs
  - crates/ecom-jobs/src/relay.rs
  - crates/ecom-jobs/src/schedules.rs
  - crates/ecom-app/src/lib.rs
---

## Decided
- `jobs.enabled` defaults to true so a normal `ecom server` delivers outbox work. Turn it off only for API-only nodes.
- Process tests that start `ecom server` run `ecom migrate` first. `TestDb` only migrates the schema, and startup fails when the apalis job tables are missing.
- `Jobs::run_once` runs due outbox rows and schedules inline without the apalis tables, so domain tests need no extra setup.
- Failed worker jobs are queued again as a delayed task with a new key. The SQLite apalis backend ignores retry delays, so a failed task would otherwise rerun at once.
- Queue pushes carry the dedupe key as the apalis idempotency key and record `job_dedupes` afterwards. Recording first would lose the job if the process died before queueing.
- Each outbox lease gets its own token in `claimed_by`, and finishing requires that token, so a worker whose lease expired cannot finish the newer lease.

## Tried and ruled out
- Leaving `jobs.enabled` off by default to spare the process tests: the server would then never deliver jobs unless an operator opted in.

## Watch out
- New schedules are due immediately, so the first `run_once` runs every registered scheduled handler.
- Handlers for scheduled jobs must take the store from `JobCtx::tenant`.

## In the code:
- `crates/ecom-app/src/config.rs` `JobsConfig`
- `crates/ecom/tests/bootstrap.rs` `Workdir::new`
- `crates/ecom/tests/app_role.rs` `migrate`
- `crates/ecom-jobs/src/workers.rs`
- `crates/ecom-jobs/src/backend.rs`
- `crates/ecom-jobs/src/relay.rs`
- `crates/ecom-jobs/src/schedules.rs`
- `crates/ecom-app/src/lib.rs` `job_handlers`, `start_jobs`
