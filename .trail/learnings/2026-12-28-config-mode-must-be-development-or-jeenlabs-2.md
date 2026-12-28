---
title: Config mode must be development or production
author: JeenLabs
date: 2026-12-28
branch: cursor/config-mode-guard-22fb
id: l-b36b51b6
scope: repo
status: active
replaces: l-6f0943cb
src: agent
touches:
  - crates/ecom-app/src/config.rs
  - crates/ecom/tests/app_role.rs
  - crates/ecom/tests/production_sqlite.rs
---

## Decided
- `load_config` accepts only `mode` values `development` and `production`. A typo such as `producton` must fail before the server decides whether to refuse SQLite.
- Do not put `deny_unknown_fields` on config structs. Figment maps every `ECOM_` env var into config, including `ECOM_TEST_DB` and `ECOM_SECRETS__KEYS`.
- Process tests that start `ecom server` must use `ECOM_MODE=development` or `production`, not `test`.
## Tried and ruled out
- Treating any mode other than `production` as development: `ECOM_MODE=producton` skipped the production SQLite refusal.
- Denying unknown config fields: CI `ECOM_TEST_DB` and `ECOM_SECRETS__KEYS` then failed extract before the mode check ran.
## In the code:
- `crates/ecom-app/src/config.rs` `validate_mode`
- `crates/ecom/tests/production_sqlite.rs` `unknown_mode_is_rejected`
- `crates/ecom/tests/app_role.rs`
