---
title: Plugin storage statements use a two-second timeout
author: JeenLabs
date: 2026-12-31
branch: cursor/plugin-tables-and-fields-22fb
id: l-d0563e7f
scope: repo
status: active
src: agent
touches:
  - crates/ecom-db/src/schema/declarative.rs
  - crates/ecom-plugin-host/src/imports.rs
  - crates/ecom-plugin-host/src/lib.rs
  - crates/ecom-plugin-host/src/plugin_data.rs
  - crates/ecom-plugin-host/tests/fixtures/payment-charge/src/lib.rs
  - crates/ecom-plugin-host/tests/host.rs
---

## Decided
- Plugin storage statements set PostgreSQL `statement_timeout` to 2 seconds and bound SQLite statements to 2 seconds. Other kernel transactions keep the 15-second timeout.
- A PostgreSQL concurrent index is recorded only after the live index is valid and matches the requested columns and uniqueness. An invalid leftover index is dropped before the retry.

In the code: `crates/ecom-plugin-host/src/imports.rs`, `crates/ecom-plugin-host/src/plugin_data.rs`.
