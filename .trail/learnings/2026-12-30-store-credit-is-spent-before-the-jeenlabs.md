---
title: Store credit is spent before the provider payment and reopened when that payment fails
author: JeenLabs
date: 2026-12-30
branch: cursor/stored-value-22fb
id: l-022d1099
scope: repo
status: active
replaces: l-c4659c22
src: agent
touches:
  - crates/domains/ecom-payments/src/store_credit.rs
  - crates/domains/ecom-pricing/src/stored_value.rs
  - crates/domains/ecom-checkout/src/stored_value.rs
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-payments/src/sessions.rs
  - crates/ecom-api/src/surfaces/store/sessions.rs
---

## Decided
- Gift cards and store credit pay through checkout payments on a hidden `store_credit` method, so coverage is the sum of taken payments and other payments charge only what is left.
- `PaymentPort::process` spends store credit before calling the provider. A failed provider payment voids that credit in the same transaction and leaves a fresh checkout draw, so the shopper can retry without applying it again.
- A gift card has one open hold at a time, enforced by a unique index. Applying it to another cart locks both carts in id order and moves the hold, because carts never expire. A holder that is completing or holds money keeps it.
- Store credit applied to a cart reserves nothing until checkout spends it. When applied stored value shrinks for any reason other than a lower total, `carts.stored_value_lost` is set. The next payment, session, or completion clears it and refuses once with `insufficient_store_credit`, so the shopper is never charged more than the amount due they saw.
- A customer's own stored value needs that customer's session on every path that creates or completes a payment. A hosted session records its opener in `payment_sessions.stored_value_owner_id`, which lets the webhook finish that cart. Changing stored value closes the cart's open sessions.
- Stored-value events carry only the record id, because catalogued events are forwarded to webhooks.
- Deleting a customer cancels and detaches their gift cards, so an assigned card does not become spendable by anyone.

## In the code:
- `crates/domains/ecom-payments/src/store_credit.rs`
- `crates/domains/ecom-pricing/src/stored_value.rs`
- `crates/domains/ecom-checkout/src/stored_value.rs`
