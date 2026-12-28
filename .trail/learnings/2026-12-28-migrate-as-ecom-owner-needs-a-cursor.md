---
title: Migrate as ecom_owner needs a superuser grant of ecom_system
author: Cursor
date: 2026-12-28
branch: tenant-tx-outbox
id: l-cbee45cb
scope: repo
status: active
src: agent
touches:
  - README.md
---

## Decided
- Production `ecom migrate` connects as `ecom_owner` and must refuse to run until a superuser has `GRANT ecom_system TO ecom_owner`. PostgreSQL 18 will not `ALTER FUNCTION claim_outbox(...) OWNER TO ecom_system` unless the migrator can `SET ROLE` to `ecom_system`.
- `ecom_owner` cannot grant that membership to itself, so the README role list is the production path and `migrate` only checks `pg_has_role`.
## Tried and ruled out
- Leaving the grant only in test bootstrap: named tests passed while `cargo run -p ecom -- migrate` as `ecom_owner` failed with `must be able to SET ROLE "ecom_system"`.
## Watch out
- Role membership is cluster-wide. Tests that revoke it must hold `pg_advisory_lock(8811003)` and restore the grant even when the assertion fails.
## In the code:
- `crates/ecom-db/src/pool.rs` `require_system_membership`
- `crates/ecom-db/src/migrations/m20261228_000005_claim_outbox.rs`
- `crates/ecom-test-support/src/lib.rs` `ensure_roles`
- `README.md` Migrate
