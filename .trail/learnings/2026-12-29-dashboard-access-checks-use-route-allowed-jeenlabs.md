---
title: "Dashboard access checks use Route::allowed and the sidebar only lists registered pages"
author: JeenLabs
date: 2026-12-29
branch: cursor/dashboard-commerce-routes-22fb
id: l-93b94c02
scope: repo
status: active
src: agent
touches:
  - ui/ecom-dashboard-core/locales/en.json
  - ui/ecom-dashboard-core/src/lib.rs
  - ui/ecom-dashboard-core/src/routes.rs
  - ui/ecom-dashboard-core/src/shell.rs
  - ui/ecom-dashboard-core/src/tests.rs
---

## Decided
- Decide whether a caller may open a dashboard route with `Route::allowed`, because Delivery, Imports and the Settings index accept any one of several permission keys. `Route::permission` keeps its single-key shape for existing callers and names the key shown on the forbidden screen.
- The shell builds its sidebar from `registered_navigation`, so screens the admin app has not mounted stay hidden. Settings also needs at least one permitted, registered settings page. The public `navigation` keeps listing every permitted entry so existing callers compile.
## Watch out
- Checking only `Route::permission` wrongly denies callers who hold an alternative key.
In the code: ui/ecom-dashboard-core/src/routes.rs, ui/ecom-dashboard-core/src/shell.rs
