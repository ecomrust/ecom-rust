---
title: Login handlers charge the per-email limit with the email they parsed
author: JeenLabs
date: 2026-12-29
branch: cursor/port-assembly-limits-22fb
id: l-c6c34090
scope: repo
status: active
src: agent
touches:
  - crates/ecom-api/src/middleware.rs
  - crates/ecom-api/src/surfaces/admin/auth.rs
  - crates/ecom-api/src/surfaces/store/mod.rs
  - crates/ecom-api/tests/auth.rs
---

## Decided
- Login and reset handlers call `EmailLimit::charge` with the email their own body parser produced. The pipeline attaches `EmailLimit` to those routes and refunds the charge with the address charge on success.
- `key_is_publishable` also reads `server_side`, so buyer addresses cost no extra query.
- `X-Forwarded-For` is split on raw bytes, because one non-ASCII byte otherwise discarded the whole line.

## Tried and ruled out
- Parsing the email in the middleware: a struct and a JSON value accept different bodies, so a repeated key, an array body, or an odd extra field skipped the email limit.

## Watch out
- A new password reset request handler must call `EmailLimit::charge`, or only the address limit applies.

## In the code:
- `crates/ecom-api/src/middleware.rs`
- `crates/ecom-api/src/surfaces/admin/auth.rs`
- `crates/ecom-api/src/surfaces/store/mod.rs`
