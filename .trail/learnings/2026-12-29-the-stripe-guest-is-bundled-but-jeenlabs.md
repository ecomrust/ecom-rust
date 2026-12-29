---
title: The Stripe guest is bundled but installed only on request
author: JeenLabs
date: 2026-12-29
branch: cursor/stripe-plugin-22fb
id: l-7d06a7b7
scope: repo
status: active
src: agent
touches:
  - crates/ecom-app/tests/checkout_complete.rs
  - crates/ecom-plugin-host/build.rs
  - crates/ecom-plugin-host/src/package.rs
  - crates/ecom-plugin-host/tests/payments.rs
  - crates/ecom-test-support/src/lib.rs
  - crates/ecom-test-support/src/stripe_mock.rs
  - crates/ecom/build.rs
---

## Decided
- `ecom.stripe` ships inside the binary with `default_enabled = false`, so operators opt in with `ecom plugin install bundled:ecom.stripe`.
- The guest always calls `https://api.stripe.com`. Tests and development reach the local mock only through `plugins.dev_http_overrides`.
- Every Stripe POST reuses the caller's idempotency key and sends only parameters fixed by the session or operation, so a retry replays.
- A completed Checkout session counts as captured only when it is paid and its intent succeeded; otherwise an unpaid completion is reported as `processing`.
- Three-decimal currencies are refused because Stripe no longer documents their scaling.
## Watch out
- Plugin host tests for Stripe use a private SQLite registry, so they run without `ECOM_TEST_DB`.
## In the code:
- `plugins/ecom.stripe/src/lib.rs`
- `crates/ecom-test-support/src/stripe_mock.rs`
- `crates/ecom-plugin-host/src/package.rs`
