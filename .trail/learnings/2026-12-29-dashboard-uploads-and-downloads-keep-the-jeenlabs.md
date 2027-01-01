---
title: Dashboard uploads and downloads keep the existing client contract
author: JeenLabs
date: 2026-12-29
branch: cursor/dashboard-commerce-routes-22fb
id: l-11fe5373
scope: repo
status: active
src: agent
touches:
  - ui/ecom-dashboard-core/src/client.rs
  - ui/ecom-dashboard-core/src/tests.rs
---

## Decided
- `StoreClient::upload` stays the public media call. Private files go through `upload_with_visibility` with `Visibility::Private`, so the existing admin media upload keeps compiling and cannot turn private or public by accident.
- `upload_to` sends the same multipart `file` part to any store route and adds an `Idempotency-Key` everywhere except `/files`, matching `StoreClient::request`.
- `download` reads only JSON `{url, expires_at}` with `expires_at` as a string, because the client is JSON-only. It accepts only a same-origin path or an http(s) URL, since callers put that URL in a link.
In the code: ui/ecom-dashboard-core/src/client.rs
