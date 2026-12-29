---
title: Session payments are returned only when checkout is definitely blocked
author: JeenLabs
date: 2026-12-29
branch: cursor/payment-sessions-22fb
id: l-44f890d5
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-payments/src/lifecycle.rs
  - crates/domains/ecom-payments/src/sessions.rs
  - crates/domains/ecom-payments/src/webhooks.rs
  - crates/domains/ecom-stores/Cargo.toml
  - crates/domains/ecom-stores/src/lib.rs
  - crates/ecom-api/src/idempotency/mod.rs
  - crates/ecom-api/src/purchase.rs
  - crates/ecom-api/src/surfaces/store/mod.rs
---

## Decided
- A payment session opens only on a cart whose sole missing requirement is the payment. Settlement returns the money when `CartPort::checkout_blockers` finds a blocker. A stale delivery quote is not a blocker, because a paid cart keeps the delivery it was priced with.
- `Payments::release_blocked` rechecks blockers under the cart lock and leaves the payment alone while any order exists for the cart.
- Webhooks complete a cart through `CartPort::complete_with_payment`, which checks under the cart lock that the session's own payment still holds the money.
- Session write routes hand their idempotency claim back only on `provider_unavailable`, since repeating those calls reuses the provider key and settles once.
- Modification events fall back only to a sent operation without its own reference.
- A provider-confirmed `processing` session stays open for 30 days so delayed payments can settle.
- `storefront_url` is validated when changed; an unchanged stored value is kept.
## In the code:
- `crates/domains/ecom-payments/src/sessions.rs`
- `crates/domains/ecom-payments/src/webhooks.rs`
- `crates/domains/ecom-payments/src/lifecycle.rs` `modify_by_event`
- `crates/domains/ecom-checkout/src/lib.rs` `holds_payment`
- `crates/ecom-api/src/idempotency/mod.rs` `release`
