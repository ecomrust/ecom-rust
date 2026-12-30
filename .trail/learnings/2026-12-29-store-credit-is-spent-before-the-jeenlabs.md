---
title: Store credit is spent before the provider payment and reopened when that payment fails
author: JeenLabs
date: 2026-12-29
branch: cursor/stored-value-22fb
id: l-c4659c22
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-checkout/src/delivery.rs
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-checkout/src/purchase.rs
  - crates/domains/ecom-checkout/src/totals.rs
  - crates/domains/ecom-payments/src/lib.rs
  - crates/domains/ecom-payments/src/lifecycle.rs
  - crates/domains/ecom-payments/src/methods.rs
  - crates/domains/ecom-payments/src/reads.rs
  - crates/domains/ecom-payments/src/sessions.rs
  - crates/domains/ecom-pricing/src/lib.rs
---

## Decided
- Gift cards and store credit pay through checkout payments on a hidden `store_credit` method, so coverage is the sum of taken payments and other payments charge only what is left.
- `PaymentPort::process` spends store credit before calling the provider. A failed provider payment voids that credit in the same transaction and leaves a fresh checkout draw, so the shopper can retry without applying it again.
- A gift card has one open hold at a time, enforced by a unique index. A second cart is refused instead of moving the hold, which would need locks on both carts.
- Store credit applied to a cart reserves nothing until checkout spends it; the losing cart is refused with `insufficient_store_credit`.
- Stored-value events carry only the record id, because catalogued events are forwarded to webhooks.
- Deleting a customer cancels and detaches their gift cards, so an assigned card does not become spendable by anyone.

## In the code:
- `crates/domains/ecom-payments/src/store_credit.rs`
- `crates/domains/ecom-pricing/src/stored_value.rs`
- `crates/domains/ecom-checkout/src/stored_value.rs`
