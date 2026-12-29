---
title: Payment sessions stay on their cart and settle under the cart lock
author: JeenLabs
date: 2026-12-29
branch: cursor/payment-sessions-22fb
id: l-fe29cafa
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - crates/domains/ecom-payments/Cargo.toml
  - crates/domains/ecom-payments/src/bindings.rs
  - crates/domains/ecom-payments/src/lib.rs
  - crates/domains/ecom-payments/src/operations.rs
  - crates/domains/ecom-payments/src/sessions.rs
  - crates/domains/ecom-payments/src/sql.rs
  - crates/ecom-api/Cargo.toml
  - crates/ecom-api/src/assembly.rs
  - crates/ecom-api/src/error.rs
---

## Decided
- `payment_sessions` rows keep their `cart_id` after checkout, so the storefront can still read and complete a session through the cart route once the order exists. The response's `order_id` comes from the linked payment.
- Session writes lock the cart, then its order, then their payments, matching checkout. The unique `payments.payment_session_id` and that lock make one payment per session.
- A settlement whose amount or currency differs from the session or cart is stored as a `void` payment with `unapplied_at`, because checkout locks a cart holding any live payment. `payments.return_unapplied` then refunds or voids it.
- A gateway session with no capture method captures at checkout, the store default; only offline methods default to manual.
- Provider binding secrets live in `store_plugin_secrets` under the payment method id, the same `owner_id` lifecycle calls send. `AppState` hands its `SecretBox` to the shared binding port.
## Watch out
- `PaymentPort::sync_owner` closes the cart's remaining open sessions when checkout prepares an order.
## In the code:
- `crates/domains/ecom-payments/src/sessions.rs`
- `crates/domains/ecom-payments/src/bindings.rs`
- `crates/ecom-api/src/surfaces/store/sessions.rs`
- `crates/ecom-api/src/state.rs`
