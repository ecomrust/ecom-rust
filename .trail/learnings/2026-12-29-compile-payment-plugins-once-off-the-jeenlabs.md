---
title: Compile payment plugins once off the async workers
author: JeenLabs
date: 2026-12-29
branch: cursor/cache-payment-plugin-22fb
id: l-d90f4796
scope: repo
status: active
replaces: l-21469268
src: agent
touches:
  - crates/ecom-plugin-host/src/lib.rs
  - crates/ecom-plugin-host/src/lifecycle.rs
  - crates/ecom-plugin-host/src/runtime.rs
---

## Decided
- `Host::reload_installed` still refills a fresh host from active bundled registry rows, checking the stored digest, because install persists only registry rows. It now also compiles payment plugins there, so each checkout reuses one `InstancePre` instead of paying for a compile.
- Install keeps the `InstancePre` it built for the self test, and reload reuses a cached one when the component bytes are unchanged, so `serve()` compiles once.
- Compilation runs in `spawn_blocking` and outside the cache mutex. Every invocation still gets a fresh `Store`.
- Directory fixtures installed with `install_package` are not bundled and cannot be reloaded by a fresh `Host`.

## Tried and ruled out
- Compiling synchronously on each payment call: overlapping SQLite completes returned 500. sqlx returns the claim's connection to the pool on a spawned task pinned to that worker's LIFO slot, and the blocking compile kept it from running past the 30 second acquire timeout.

## Watch out
- A server restart now compiles the payment plugin before it listens.
- Overlapping completes on the unmodified code with a non-blocking provider showed no other race.

## In the code:
- `crates/ecom-plugin-host/src/lifecycle.rs`
- `crates/ecom-plugin-host/src/runtime.rs`
- `crates/ecom-plugin-host/src/lib.rs`
