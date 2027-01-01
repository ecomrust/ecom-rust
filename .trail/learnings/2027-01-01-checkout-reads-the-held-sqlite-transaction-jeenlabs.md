---
title: Checkout reads the held SQLite transaction and a shipping fallback runs once
author: JeenLabs
date: 2027-01-01
branch: cursor/plugin-failure-policy-22fb
id: l-d01530fe
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/ecom-kernel/src/lib.rs
  - crates/ecom-kernel/src/tx.rs
  - crates/ecom-plugin-host/build.rs
  - crates/ecom-plugin-host/src/extensions.rs
  - crates/ecom-plugin-host/src/lib.rs
  - crates/ecom-plugin-host/src/package.rs
  - crates/ecom-plugin-host/src/policy.rs
  - crates/ecom-plugin-host/tests/host.rs
---

## Decided
- SQLite keeps one pool connection. While checkout holds the cart transaction, status and policy reads use that published transaction, including when the caller did not pass the enabled list.
- A checkout plugin missing from the enabled list is still checked. A suspended plugin follows the checkout policy instead of being skipped as absent.
- A shipping fallback calls the alternative once. If that call fails, the host returns `plugin_unavailable` and does not start another fallback.
- The breaker opens only when the locked row is still `closed` and the stored count has reached 5, or when a half-open probe failed.
- A suspended route uses the same half-open gate as a hook. The route transaction finishes before the breaker write, because SQLite cannot open a second connection while that transaction is held.

## Tried and ruled out
- Calling `compute_calculator` again from the fallback: two trapping calculators called each other until the host stack overflowed.
- Treating a checkout plugin missing from the enabled list as absent: a suspended fail-policy requirement was skipped and checkout continued.
- Skipping the operator override whenever SQLite checkout had the enabled list: a skip override was ignored and the trap failed checkout.
- Opening the breaker whenever the stored count was at least 5: concurrent failures raised `open_count` more than once.
- Returning `plugin_unavailable` for a suspended route without claiming the probe: the route never recovered after `retry_at`.
- Reading `store_plugins` on the pool while a SQLite cart write was held and no enabled list was passed: `checkout_requirements` waited on the only connection.

In the code: `crates/ecom-kernel/src/tx.rs` (`with_held_tx`), `crates/domains/ecom-checkout/src/lib.rs`, `crates/ecom-plugin-host/src/policy.rs` (`store_plugin_status`, `lookup_override`, `gate_call`, `update_breaker`), `crates/ecom-plugin-host/src/extensions.rs` (`calculator_fallback`, `checkout_requirements`, `handle_route`).
