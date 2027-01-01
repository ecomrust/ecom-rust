---
title: Refund retries wait one minute per attempt already made
author: JeenLabs
date: 2026-12-29
branch: cursor/payment-sessions-22fb
id: l-73d28657
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-payments/src/lib.rs
  - crates/domains/ecom-payments/src/lifecycle.rs
  - crates/domains/ecom-payments/tests/lifecycle.rs
  - crates/ecom-api/src/purchase.rs
  - crates/ecom-api/tests/payments.rs
  - crates/ecom-app/Cargo.toml
  - crates/ecom-app/src/lib.rs
  - crates/ecom-app/tests/jobs.rs
---

## Decided
- A refund retry is claimed only after `attempts` minutes have passed since the failed attempt. The reservation's job and the retry job can both fire, and the gate keeps them from using two attempts back to back.
- `payments.flag_stale_operations` locks each order, which releases abandoned unsent claims, and marks sent operations older than ten minutes `outcome_unknown` and `needs_review` while leaving them `processing`.
## Watch out
- Tests that retry a refund must move `refunds.updated_at` back.
## In the code:
- `crates/domains/ecom-payments/src/lifecycle.rs` `execute_refund`, `flag_stale_operations`
- `crates/ecom-app/src/lib.rs` `job_handlers`
