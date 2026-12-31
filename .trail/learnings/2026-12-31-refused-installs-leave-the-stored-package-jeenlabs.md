---
title: Refused installs leave the stored package and grants
author: JeenLabs
date: 2026-12-31
branch: cursor/plugin-snapshot-swap-22fb
id: l-6f3665ea
scope: repo
status: active
src: agent
touches:
  - crates/ecom-plugin-host/src/lifecycle.rs
  - crates/ecom-plugin-host/tests/host.rs
---

## Decided
- The stored package is written only after the install transaction accepts the package. Reload refuses a stored component whose digest does not match the active row.
- Reusing a version row replaces its capability rows from the new manifest. A grant is kept only when that same capability was already granted. A newly declared capability stays requested, and a capability the new manifest dropped is removed.

## Tried and ruled out
- Writing the stored package before persist_install: a refused install still replaced component.wasm, and the next reload ran the refused bytes.
- Leaving reused capability rows unchanged: a reinstall kept grants the new manifest no longer declared and never requested a newly declared capability.
