---
title: Signed reload checks the archive component
author: JeenLabs
date: 2026-12-31
branch: cursor/plugin-snapshot-swap-22fb
id: l-f42e56cd
scope: repo
status: active
src: agent
touches:
  - crates/ecom-plugin-host/src/lifecycle.rs
  - crates/ecom-plugin-host/tests/host.rs
---

## Decided
- Reload of a stored package compiles the on-disk component only when those bytes match the active row. An unsigned package must match the component digest. A signed package must keep package.ecompkg at the active archive digest, and the stored component must equal the component inside that archive.

## Tried and ruled out
- Accepting a signed reload because package.ecompkg still matched the active digest: replacing component.wasm then ran a component the signed row did not name.
