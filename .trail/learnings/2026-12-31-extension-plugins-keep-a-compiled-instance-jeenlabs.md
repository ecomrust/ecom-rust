---
title: Extension plugins keep a compiled instance without a provider
author: JeenLabs
date: 2026-12-31
branch: cursor/plugin-extension-points-22fb
id: l-9193ea6b
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/ecom-api/src/assembly.rs
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/middleware.rs
  - crates/ecom-api/src/routing.rs
  - crates/ecom-api/src/surfaces.rs
  - crates/ecom-jobs/src/workers.rs
  - crates/ecom-kernel/src/permissions.rs
  - crates/ecom-kernel/src/plugins.rs
---

## Decided
- Cache a compiled instance when a plugin declares a hook, route, job, calculator, or checkout requirement, even if it offers no provider, because provider-only caching left those exports unloaded and calls failed with plugin is not loaded.
## In the code:
- `cache_package` in `crates/ecom-plugin-host/src/lifecycle.rs` treats `required_exports` as a reason to keep the instance.
