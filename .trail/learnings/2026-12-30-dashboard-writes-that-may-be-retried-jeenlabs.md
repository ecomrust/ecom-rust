---
title: Dashboard writes that may be retried hold one idempotency key
author: JeenLabs
date: 2026-12-30
branch: cursor/csv-upload-key-22fb
id: l-aa4dbfc2
scope: repo
status: active
replaces: l-84da3fd8
src: agent
touches:
  - ui/ecom-dashboard-core/src/client.rs
  - ui/ecom-dashboard-core/src/tests.rs
---

## Decided
- `StoreClient::request_with_key` sends a caller-held `Idempotency-Key` from `new_idempotency_key`, so a retry after a lost response replays the first write. `StoreClient::request` still mints a fresh key on every call.
- `StoreClient::upload_to_with_key` does the same for a CSV upload. `upload_to` still mints a fresh key on every call. `/files` still carries no key.
- The client rejects keys outside 1 to 255 visible ASCII characters before sending, because the admin API drops a non-ASCII `Idempotency-Key` header and would run the write without idempotency.
- Reads and `/files` still carry no key, matching the routes the admin API treats as idempotent.

## Watch out
- A caller must reuse a key only for the same method, path, and body, and mint a new one once the form or the chosen file changes.

## In the code:
- `ui/ecom-dashboard-core/src/client.rs`: `request_with_key`, `upload_to`, `upload_to_with_key`
- `ui/ecom-dashboard-core/src/tests.rs`
