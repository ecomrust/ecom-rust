---
title: "Cart completion guards edits, checks coverage, and reopens declined carts"
author: JeenLabs
date: 2026-12-29
branch: cursor/checkout-complete-22fb
id: l-01fb8681
scope: repo
status: active
replaces: l-55776bf7
src: agent
touches:
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-payments/src/lib.rs
  - crates/domains/ecom-orders/src/lib.rs
  - crates/ecom-app/tests/checkout_complete.rs
---

## Decided
- Every cart mutation calls `guard_edit` in its own transaction after locking the cart, and payment creation reaches it through `CartPort::lock_for_edit`. Edits made during a provider call otherwise left finalize allocating stock the order did not contain.
- Finalize allocates stock from the draft order's lines because cancel releases those same lines.
- Prepare calls `PaymentPort::sync_owner` under the cart lock to set the checkout payment to the draft total and require that payments cover it. A payment created before a later edit otherwise undercharged the order.
- `rollback_draft` discards a declined or stale draft and returns its payments to the cart, so the shopper can edit or complete again.
- Only a newly created draft moves a `failed` payment back to `checkout`. `PaymentPort::process` keeps refusing `failed` so a complete that waited on the declined attempt does not charge again.
- A complete that finds another request's claim in flight waits outside any transaction until the claim settles or, after ten minutes, becomes `outcome_unknown`.

## Tried and ruled out
- Reading `completed_at` as an optional string failed silently on PostgreSQL. Timestamp columns are checked in SQL with `IS NOT NULL`.
- An `OrderPort::discard_draft` method cannot be reached from `CartPort::lock_for_edit`, so rollback lives in checkout and one guard serves every mutation.
- A five-second blocking sleep inside `payments.process` held a transaction and gave up before slow provider calls finished.

## Watch out
- A waiter whose draft was discarded sees `no_payment_found`, which checkout reports as `payment_failed`.

## In the code:
- `crates/domains/ecom-checkout/src/lib.rs`
- `crates/domains/ecom-orders/src/lib.rs`
- `crates/domains/ecom-payments/src/lib.rs`
- `crates/ecom-app/tests/checkout_complete.rs`
