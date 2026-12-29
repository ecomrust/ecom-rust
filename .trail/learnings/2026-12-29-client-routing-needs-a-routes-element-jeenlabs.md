---
title: Client routing needs a Routes element to update the address bar
author: JeenLabs
date: 2026-12-29
branch: cursor/portal-framework-22fb
id: l-eddf6b9c
scope: repo
status: active
src: agent
touches:
  - ui/ecom-dashboard-core/src/shell.rs
---

## Decided
- The dashboard shell keeps an empty wildcard `<Routes>` inside `<Router>` and dispatches pages itself. Without any `<Routes>`, `leptos_router` re-renders on a link click but never pushes the new URL, so reloads and the back button land on the wrong page.

## Tried and ruled out
- Reading `use_location()` under a bare `<Router>`: the page changed while the address bar stayed on the old path.

## In the code:
- `ui/ecom-dashboard-core/src/shell.rs`
