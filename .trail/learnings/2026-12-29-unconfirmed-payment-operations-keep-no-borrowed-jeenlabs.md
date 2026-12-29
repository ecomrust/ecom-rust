---
title: Unconfirmed payment operations keep no borrowed reference
author: JeenLabs
date: 2026-12-29
branch: cursor/stripe-plugin-22fb
id: l-276b6840
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-payments/src/bindings.rs
  - crates/domains/ecom-payments/src/lib.rs
  - crates/domains/ecom-payments/src/lifecycle.rs
  - crates/domains/ecom-payments/src/methods.rs
  - crates/domains/ecom-payments/src/operations.rs
  - crates/domains/ecom-payments/src/webhooks.rs
  - crates/ecom-api/src/lib.rs
  - crates/ecom-api/src/openapi.rs
  - crates/ecom-api/src/surfaces/admin/payments.rs
---

## Decided
- A capture or refund whose outcome is unknown and has no operation reference of its own stores no reference, so the webhook that later names it can settle it.
- The Stripe guest maps `payment_intent.succeeded` and `payment_intent.canceled` to capture and void events for that reason.
- A cart payment not yet taken is treated as missing once its method is retired. `sync_owner` rechecks the method under the cart lock with a share lock on the method row.
- A cart that already holds money does not need an active payment method to complete.
- `webhook_secret` may be omitted when a method is created, and inbound webhooks are refused until it is set.
## In the code:
- `crates/domains/ecom-payments/src/operations.rs` `pending_reference`
- `crates/domains/ecom-payments/src/methods.rs` `hold`
- `crates/domains/ecom-checkout/src/lib.rs` `checkout_payment`
- `crates/domains/ecom-payments/src/webhooks.rs` `receive_webhook`
