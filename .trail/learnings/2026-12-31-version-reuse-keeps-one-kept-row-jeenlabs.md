---
title: Version reuse keeps one kept row and standby
author: JeenLabs
date: 2026-12-31
branch: cursor/plugin-snapshot-swap-22fb
id: l-ff4cfe97
scope: repo
status: active
replaces: l-df821fa0
src: agent
touches:
  - crates/ecom-plugin-host/src/lifecycle.rs
  - crates/ecom-plugin-host/tests/host.rs
---

## Decided
- Mutating requests re-pin the cloned snapshot on the spawn. Lifecycle writes take a per-plugin lock and publish the database active version.
- Tax, shipping, and email cannot be uninstalled while a live store exists. Payments refuse uninstall only when a store still selects them.
- A kept version row is reused only after uninstall. Reinstalling the already active package while the plugin stays installed leaves standby in place so rollback still works.
- Digest and version must name the same kept row. A new version whose digest already belongs to another row is refused, and a reinstall writes the new digest onto the reused row. Purge deletes kept version rows.

## Tried and ruled out
- Matching digest OR version on every install: a version bump with the same bytes rewrote the previous row, reinstalling the active package retired standby, and a package could match two kept rows.
