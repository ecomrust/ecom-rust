---
title: Credential rate limits charge only failed attempts
author: JeenLabs
date: 2026-12-29
branch: cursor/port-assembly-limits-22fb
id: l-3170b81a
scope: repo
status: active
src: agent
touches:
  - crates/ecom-api/src/error.rs
  - crates/ecom-api/src/middleware.rs
  - crates/ecom-api/src/state.rs
  - crates/ecom-api/tests/auth.rs
  - crates/ecom-api/tests/catalog.rs
  - crates/ecom-api/tests/routes.rs
  - crates/ecom-app/src/lib.rs
  - crates/ecom-kernel/src/ports.rs
---

## Decided
- Login, refresh, password reset completion, and discount code entry refund a successful request. Session tests and the admin browser flow sign in and refresh repeatedly from one address, and the documented limits are meant to stop guessing.
- Registration, password reset requests, and inbound webhooks charge every request, because their successful calls are the abuse.
- The limiter keeps at most 10,000 buckets keyed by store, route class, and client. When full it drops expired buckets and then the least loaded quarter.
- Sensitive routes are classified by their registered method and path in `RouteClass::of`, so later reset, discount code, and webhook routes are limited once mounted through the pipeline.

## Tried and ruled out
- Loosening limits in development mode: development is the default mode, so most servers would lose the limit.
- Reading `X-Forwarded-For`: no trusted proxies are configured, so any client could pick its own bucket.

## Watch out
- `serve()` must keep `into_make_service_with_connect_info`, or every client shares one bucket.
- An inbound webhook route mounted outside `SurfaceRouter` needs the same limiter applied.
- Setup is not limited, because a validation test sends six rejected setup requests in a row.

## In the code:
- `crates/ecom-api/src/middleware.rs`
- `crates/ecom-api/src/state.rs`
- `crates/ecom-app/src/lib.rs`
