---
title: Dashboard client refreshes the staff token on any tenant 401
author: JeenLabs
date: 2026-12-29
branch: cursor/portal-framework-22fb
id: l-23421df8
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - Cargo.toml
---

## Decided
- The dashboard client reactively refreshes on every 401 from an authenticated call, because the admin API currently reports expired access tokens as `invalid_token`, not only `token_expired`.
- `AdminClient` wraps its single-threaded state in `SendWrapper` so portal pages can capture it inside Leptos `view!` closures and `Callback`s, which require `Send`.
- `MeResponse.current` stays a JSON `Value` because the `/me` contract does not fix its shape.

## Tried and ruled out
- Keeping a bare `Rc` inside `AdminClient`: Leptos rejects any reactive closure that captures it.

## In the code:
- `ui/ecom-dashboard-core/src/client.rs`
- `ui/ecom-dashboard-core/src/shell.rs`
