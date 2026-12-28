---
title: Live store search must use the server port assembly
author: JeenLabs
date: 2026-12-28
branch: cursor/store-browse-search-22fb
id: l-62991282
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - crates/ecom-app/Cargo.toml
  - crates/ecom-app/src/lib.rs
  - crates/ecom-api/src/state.rs
---

## Decided
- The running server builds ports in `commerce_ports` inside `ecom-app`. `AppState::commerce` is only the API test helper. Store `filter[search][contains]` stays unimplemented unless `commerce_ports` sets `ports.search` to `DatabaseSearch` on the same database handle.
- A live check binds a TCP server with that `commerce_ports` assembly and the plugin host, then calls `GET /api/v1/store/products?filter[search][contains]=hel`. Passing `AppState::commerce` tests is not enough.

## Tried and ruled out
- Treating `AppState::commerce` as the running server: tests returned 200 while `commerce_ports` still left `ports.search` unimplemented and the live search call returned 500.

## Watch out
- Setup tokens and API-key peppers are process-local. A separate `ecom server` process cannot reuse keys issued by another process, so the live proof boots the same assembly in the test process.

## In the code:
- `crates/ecom-app/src/lib.rs`
- `crates/ecom-app/tests/live_store_search.rs`
- `crates/ecom-api/src/state.rs`
