---
title: Customer session changes lock the customer row first
author: JeenLabs
date: 2026-12-29
branch: cursor/customer-accounts-22fb
id: l-96acdfc0
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - README.md
  - crates/domains/ecom-customers/Cargo.toml
  - crates/domains/ecom-customers/src/lib.rs
  - crates/domains/ecom-customers/src/sql.rs
  - crates/domains/ecom-identity/src/customer.rs
  - crates/domains/ecom-identity/src/lib.rs
  - crates/domains/ecom-identity/src/tokens.rs
  - crates/domains/ecom-platform/src/email.rs
  - crates/ecom-api/Cargo.toml
---

## Decided
- Every customer login, refresh, logout, and reset locks the customer row through `CustomerPort::lock` before touching credentials, sessions, or tokens, so those changes serialize in one order.
- Reusing a consumed customer refresh token always revokes the session. The staff grace period is left out because the storefront coalesces refreshes itself.
- Refresh and logout accept the publishable key alone and ignore a stale bearer, because clients call them once the access token has expired.
- The reset job mints the token and uses its outbox id as the email dedupe key. A replayed job whose email was sent leaves the delivered token alone.
- Jobs read the token pepper from `Ports::token_pepper`, which `AppState::new` fills.

## In the code:
- `crates/domains/ecom-identity/src/customer.rs` `refresh`, `send_reset`, `complete_reset`
- `crates/ecom-api/src/surfaces/store/auth.rs`
