---
title: Hosted payment plugin tests need a longer nextest timeout
author: JeenLabs
date: 2026-12-28
branch: cursor/payment-test-timeout-22fb
id: l-d3472519
scope: repo
status: active
src: agent
touches:
  - ".config/nextest.toml"
  - crates/ecom-plugin-host/build.rs
  - crates/ecom-plugin-host/tests/payments.rs
---

## Decided
- Raise the nextest `ci` profile slow-timeout from 60s to 180s in `.config/nextest.toml`. Hosted PostgreSQL CI killed `ecom-plugin-host::payments` tests at 60s even though the same tests finish near 50s locally.
- Prebuild the payment-charge fixture in `crates/ecom-plugin-host/build.rs` and load those bytes from `OUT_DIR` in `crates/ecom-plugin-host/tests/payments.rs`, so the timed test does not also run `cargo build` for `wasm32-wasip2`.

## Tried and ruled out
- Leaving the 60s kill in place: GitHub Actions postgres job timed out `bundled_payments_charge_after_new_host`, `install_bundled_ecom_payments`, and `payment_fixture_charge_succeeds`.
