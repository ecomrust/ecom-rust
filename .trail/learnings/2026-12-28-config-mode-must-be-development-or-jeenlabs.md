---
title: Config mode must be development or production
author: JeenLabs
date: 2026-12-28
branch: cursor/config-mode-guard-22fb
id: l-6f0943cb
scope: repo
status: active
src: agent
touches:
  - crates/ecom-app/src/config.rs
  - crates/ecom-app/src/lib.rs
  - crates/ecom/tests/production_sqlite.rs
---

## Decided
- `load_config` accepts only `mode` values `development` and `production`. A typo such as `producton` must fail before the server decides whether to refuse SQLite.
- Config structs deny unknown fields so a misspelled key cannot silently drop a production database URL.
## Tried and ruled out
- Treating any mode other than `production` as development: `ECOM_MODE=producton` skipped the production SQLite refusal and continued as a development server.
## In the code:
- `crates/ecom-app/src/config.rs` `validate_mode`
- `crates/ecom/tests/production_sqlite.rs` `unknown_mode_is_rejected`
