---
title: Bundled upgrade can reactivate an earlier digest row
author: JeenLabs
date: 2026-12-31
branch: cursor/plugin-snapshot-swap-22fb
id: l-f3b44383
scope: repo
status: active
src: agent
touches:
  - crates/ecom-plugin-host/src/lifecycle.rs
---

## Decided
- A normal install refuses a new version whose digest already belongs to another kept row. A bundled upgrade may reactivate the kept row that already holds the embedded digest and move that row to the newer version, because reload must restore the embedded component after a later package replaced it.

## Tried and ruled out
- Applying the normal digest refusal to bundled upgrade: reload then failed to reactivate the earlier embedded component.
