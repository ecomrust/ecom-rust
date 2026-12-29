---
title: Shell reads the login return path from the raw query string
author: JeenLabs
date: 2026-12-29
branch: cursor/portal-framework-22fb
id: l-6e9ecffc
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - Cargo.toml
  - README.md
  - crates/ecom-app/src/portals.rs
  - crates/ecom-app/tests/admin_assets.rs
  - ui/ecom-dashboard-core/Cargo.toml
  - ui/ecom-dashboard-core/locales/en.json
  - ui/ecom-dashboard-core/src/client.rs
  - ui/ecom-dashboard-core/src/routes.rs
  - ui/ecom-dashboard-core/src/shell.rs
---

## Decided
- Decode the `next` query value once from the raw search string. `leptos_router`'s `ParamsMap` decodes values a second time and corrupts encoded `&`, `+` and `%`.
- Send a user back to the store picker after a 403 only when another store exists and none stays remembered, because the picker automatically reopens a single or remembered store.
- Hold the `ecom-admin-refresh` Web Lock during refresh through dynamic lookup, since web-sys gates `LockManager` behind unstable APIs.
- `MeResponse.current` is now `Option<Store>`, the `{id, name}` shape the server plan specifies.

## Tried and ruled out
- Always returning to the picker after a 403 on `/me`: with a single store the shell looped between the two paths.

## In the code:
- `ui/ecom-dashboard-core/src/routes.rs`
- `ui/ecom-dashboard-core/src/shell.rs`
- `ui/ecom-dashboard-core/src/client.rs`
