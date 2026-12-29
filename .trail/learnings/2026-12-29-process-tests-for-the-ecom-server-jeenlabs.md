---
title: Process tests for the ecom server run in their own working directory
author: JeenLabs
date: 2026-12-29
branch: cursor/admin-session-api-22fb
id: l-411c4718
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - README.md
  - crates/domains/ecom-identity/src/api_keys.rs
  - crates/domains/ecom-identity/src/lib.rs
  - crates/ecom-app/Cargo.toml
  - crates/ecom-app/src/lib.rs
  - crates/ecom-cli/src/lib.rs
  - crates/ecom-db/src/migrations/mod.rs
  - crates/ecom-db/src/system.rs
  - crates/ecom-db/tests/migrate.rs
---

## Decided
- Start `ecom server` and operator commands from a temporary working directory in tests. Development startup writes `.ecom/dev-secrets.toml` into the current directory, and an operator command must share that directory with the server to read the same keys.
- Wait well over 8 seconds for a fresh test server, because the first boot compiles the bundled payments plugin to install it.

## In the code:
- `crates/ecom/tests/bootstrap.rs`
- `crates/ecom/tests/app_role.rs`
- `crates/ecom-app/src/lib.rs` `serve`
