---
title: Rate limits trust forwarded addresses only from known callers
author: JeenLabs
date: 2026-12-29
branch: cursor/port-assembly-limits-22fb
id: l-4af3b603
scope: repo
status: active
replaces: l-3170b81a
src: agent
touches:
  - README.md
  - crates/ecom-api/src/assembly.rs
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/middleware.rs
  - crates/ecom-api/src/state.rs
  - crates/ecom-api/tests/auth.rs
  - crates/ecom-api/tests/checkout_cart.rs
  - crates/ecom-app/src/config.rs
  - crates/ecom-app/src/secrets.rs
  - crates/ecom-app/tests/checkout_complete.rs
---

## Decided
- Login, refresh, password reset completion, and discount code entry refund a successful request. Session tests and the admin browser flow sign in and refresh repeatedly from one address, and the documented limits are meant to stop guessing.
- A refund applies only while its bucket is in the same epoch, so a slow success cannot forgive a failure charged after the bucket started over.
- Registration and password reset requests charge every request, because their successful calls are the abuse.
- The email bucket reads the body as a JSON value, matching the store login handler, which keeps the last repeated `email` key.
- `X-Forwarded-For` counts only when the socket peer is in `server.trusted_proxies`, and `X-Ecom-Buyer-IP` counts only for server-side Store keys. A server-side key is capped at 20 times the route limit so a leaked key cannot rotate buyer addresses freely.
- The inbound webhook route calls `ecom_api::limit_webhook` with the resolved endpoint id. Keying on the raw path would let made-up endpoints fill the table.
- The limiter keeps at most 10,000 buckets. When full it drops expired buckets and then the least loaded quarter.

## Tried and ruled out
- Loosening limits in development mode: development is the default mode, so most servers would lose the limit.
- Classifying webhook paths in the pipeline: the pipeline only runs under the Store and Admin surfaces.

## Watch out
- `serve()` must keep `into_make_service_with_connect_info`, or every client shares one bucket.
- Setup is not limited, because a validation test sends six rejected setup requests in a row.

## In the code:
- `crates/ecom-api/src/middleware.rs`
- `crates/ecom-app/src/config.rs`
- `crates/ecom-app/src/lib.rs`
