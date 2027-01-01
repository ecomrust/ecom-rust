---
title: Public file serving accepts only verified raster images
author: JeenLabs
date: 2026-12-29
branch: cursor/catalog-editing-api-22fb
id: l-2ddbe540
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-catalog/src/lib.rs
  - crates/ecom-api/src/error.rs
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/middleware.rs
  - crates/ecom-api/src/openapi.rs
  - crates/ecom-api/src/routing.rs
  - crates/ecom-api/src/surfaces/admin/catalog.rs
  - crates/ecom-api/src/surfaces/store/mod.rs
  - crates/ecom-api/tests/catalog_gaps.rs
  - crates/ecom-api/tests/openapi.rs
---

## Decided
- `/files/public/` serves only raster images whose stored key matches exactly and whose bytes still sniff as the stored type, so no script-capable content is shown inline.
- Catalog product reads load variants, stock, prices, categories and media in batches through kernel ports, so a listing page does not query once per product.
- Admin media URLs are root-relative for the portal CSP, and Store media URLs are absolute on `public_url`.

## In the code:
- `crates/ecom-kernel/src/files.rs` `open_public`
- `crates/ecom-api/src/files.rs`
- `crates/domains/ecom-catalog/src/lib.rs` `load_products`
- `crates/domains/ecom-catalog/src/media.rs`
