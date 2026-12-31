---
title: Plugin job enqueue stays on the route transaction
author: JeenLabs
date: 2026-12-31
branch: cursor/plugin-extension-points-22fb
id: l-f4cd1496
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-identity/src/access.rs
  - crates/ecom-api/src/middleware.rs
  - crates/ecom-api/src/surfaces/plugins.rs
  - crates/ecom-api/tests/plugin_extensions.rs
  - crates/ecom-jobs/src/workers.rs
  - crates/ecom-kernel/src/lib.rs
  - crates/ecom-kernel/src/permissions.rs
  - crates/ecom-kernel/src/plugins.rs
  - crates/ecom-kernel/tests/ports_registry.rs
---

## Decided
- A plugin route opens one tenant transaction, enqueues `plugins.run_job` on that transaction, and commits only if the guest returns success. The outbox id is written back into the job payload so `job-runner.run` receives that id.
## Tried and ruled out
- Committing enqueue on its own transaction: a route that failed after enqueue still left the job queued, and every run received id `job`.
## In the code
- `crates/ecom-plugin-host/src/extensions.rs` `handle_route` and `route_enqueue`.
