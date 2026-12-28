---
title: SQLite workspace runs must exclude the isolation binary
author: JeenLabs
date: 2026-12-28
branch: cursor/foundation-ci-22fb
id: l-5413de19
scope: repo
status: active
src: agent
touches:
  - crates/ecom-db/tests/isolation.rs
---

## Decided
- The isolation suite panics unless `ECOM_TEST_DB=postgres`. A SQLite or mixed workspace run that includes that binary fails the process, so dialect jobs exclude `binary(isolation)` and a separate PostgreSQL job runs `--test isolation`.
- Isolation connects as `ecom_app` only. Existing RLS tests skip on the wrong dialect; this suite must fail instead, including when PostgreSQL is missing.

## In the code
- `crates/ecom-db/tests/isolation.rs`
- `.github/workflows/ci.yml`
