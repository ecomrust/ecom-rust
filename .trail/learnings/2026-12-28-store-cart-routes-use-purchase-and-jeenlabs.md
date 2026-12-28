---
title: Store cart routes use Purchase and Customer access
author: JeenLabs
date: 2026-12-28
branch: cursor/store-route-access-22fb
id: l-dff53d37
scope: repo
status: active
src: agent
touches:
  - crates/ecom-api/tests/routes.rs
---

## Decided
- `crates/ecom-api/tests/routes.rs` accepts Store `Access::Purchase` and `Access::Customer` as well as `Access::Public` and `Access::Storefront`. Cart reads and writes use `Access::Purchase`; associate uses `Access::Customer`.
- Keep seller and MCP unmounted.

## Tried and ruled out
- Leaving the route table test at Public or Storefront only: hosted CI failed `route_table_is_valid` on `.get("/carts/{id}", Access::Purchase, ...)`.
