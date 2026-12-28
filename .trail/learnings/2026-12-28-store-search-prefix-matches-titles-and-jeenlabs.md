---
title: Store search prefix-matches titles and rechecks visibility
author: JeenLabs
date: 2026-12-28
branch: cursor/store-browse-search-22fb
id: l-89bc2b40
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - crates/domains/ecom-catalog/src/lib.rs
  - crates/domains/ecom-platform/Cargo.toml
  - crates/domains/ecom-platform/src/lib.rs
  - crates/ecom-api/Cargo.toml
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/openapi.rs
  - crates/ecom-api/src/state.rs
  - crates/ecom-api/src/surfaces/store/mod.rs
  - crates/ecom-api/tests/openapi.rs
---

## Decided
- Store product lists keep only products that catalog visibility accepts: active, published on the request channel, and priced.
- `filter[search][contains]` calls database search, then drops hits that fail that visibility check. An empty contains value returns an empty list.
- PostgreSQL `websearch_to_tsquery('simple', q)` does not treat `hel` as a prefix of `Hello`, so a single alphanumeric token also matches with `to_tsquery('simple', 'hel:*')`. SQLite uses FTS5 `hel*`.
- Activating or updating a product writes `search_documents`, and SQLite also updates `search_documents_fts` in the same transaction.
- New categories are published on the default channel at create time so Store category reads can apply ancestor publication.

## Tried and ruled out
- Holding `&Request` across an await in Store handlers: Axum then rejects the handler because the future is not `Send`.

## Watch out
- The running server still assembles ports in `ecom-app`. API tests register `DatabaseSearch` on `AppState::commerce`. Until that server assembly also sets `ports.search`, a live `filter[search][contains]` call stays unimplemented.

## In the code:
- `crates/domains/ecom-catalog/src/browse.rs`
- `crates/domains/ecom-platform/src/lib.rs`
- `crates/ecom-api/src/surfaces/store/mod.rs`
- `crates/ecom-api/src/state.rs`
