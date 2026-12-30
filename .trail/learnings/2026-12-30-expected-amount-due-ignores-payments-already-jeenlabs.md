---
title: Expected amount due ignores payments already taken
author: JeenLabs
date: 2026-12-30
branch: cursor/stored-value-22fb
id: l-9c3bd09a
scope: repo
status: active
src: agent
touches:
  - "crates/domains/ecom-checkout/src/stored_value.rs#expect_due"
  - "crates/domains/ecom-checkout/src/lib.rs#refit_refused"
---

## Decided
- `expect_due` compares `expected_amount_due` with the cart total minus applied stored value. It does not subtract a payment already taken, so confirming a paid hosted session with the amount the shopper saw before paying still matches.
- `refit_refused` leaves `carts.stored_value_lost` set when a background caller such as a webhook refuses, because the shopper never sees that refusal.
