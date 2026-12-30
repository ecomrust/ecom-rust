---
title: CSV files stream to their own storage apart from media
author: JeenLabs
date: 2026-12-30
branch: cursor/csv-import-export-22fb
id: l-0ff5b6a9
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - crates/domains/ecom-catalog/src/lib.rs
  - crates/domains/ecom-customers/src/lib.rs
  - crates/domains/ecom-inventory/src/admin.rs
  - crates/domains/ecom-inventory/src/lib.rs
  - crates/domains/ecom-platform/Cargo.toml
  - crates/domains/ecom-platform/src/lib.rs
  - crates/domains/ecom-platform/src/retry.rs
  - crates/domains/ecom-pricing/src/lib.rs
  - crates/domains/ecom-pricing/src/tax.rs
---

## Decided
- Store CSV uploads, exports, and templates under a `csv` storage key segment. Media downloads and digital assets refuse those keys, so a media permission cannot open a customer export.
- Stream the CSV upload to disk inside the request pipeline and fingerprint its digest for idempotency. The pipeline otherwise buffers whole bodies, which would hold 100 MiB in memory.
- Lock the import row before each import row and commit the written record with the row status, so replayed or overlapping jobs never apply a row twice.
- Undo the formula-escape quote on import, so an exported file imports back unchanged.

In the code: `crates/ecom-kernel/src/files.rs`, `crates/ecom-api/src/middleware.rs`, `crates/domains/ecom-platform/src/csv.rs`.
