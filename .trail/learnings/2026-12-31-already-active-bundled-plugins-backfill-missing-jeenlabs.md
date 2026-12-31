---
title: Already-active bundled plugins backfill missing grants
author: JeenLabs
date: 2026-12-31
branch: cursor/plugin-capability-approval-22fb
id: l-5d6358f4
scope: repo
status: active
src: agent
touches:
  - crates/ecom-plugin-host/src/lib.rs
  - crates/ecom-plugin-host/src/lifecycle.rs
---

## Decided
- `ensure_bundled` and `reload_installed` write the declared bundled grants when an already-active bundled version has no `plugin_capabilities` rows. A Phase 3 database left that table empty, and gated tax, SMTP, and Stripe imports now read the grant set.
- Capability grant and deny lock the pending `plugin_versions` row with `FOR UPDATE` on PostgreSQL before updating a requested row and checking whether any requested row remains. The last concurrent grant and deny then activate in the same transaction.
## Tried and ruled out
- Returning from `ensure_bundled` as soon as the plugin is active: reload then loaded an empty grant set and tax failed.
- Updating capability rows without locking the pending version: on PostgreSQL both last decisions could commit and leave the version `pending_approval`.
