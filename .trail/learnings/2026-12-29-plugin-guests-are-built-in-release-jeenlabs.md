---
title: Plugin guests are built in release mode to keep host compilation fast
author: JeenLabs
date: 2026-12-29
branch: cursor/plugin-host-imports-22fb
id: l-e3683018
scope: repo
status: active
src: agent
touches:
  - crates/ecom-plugin-host/build.rs
  - crates/ecom/build.rs
---

## Decided
- Both build scripts compile guests with `--release`. Debug guests were about five times larger, and compiling two bundled guests at server start pushed the bootstrap test past the nextest timeout.
- The bundled guest version must change whenever this build mode changes, because the component digest changes.

## In the code:
- `crates/ecom-plugin-host/build.rs`
- `crates/ecom/build.rs`
