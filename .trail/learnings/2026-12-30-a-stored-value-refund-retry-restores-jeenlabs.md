---
title: A stored-value refund retry restores only what the payment has not already put back
author: JeenLabs
date: 2026-12-30
branch: cursor/returns-22fb
id: l-3b8aed0f
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-pricing/src/stored_value.rs
  - crates/ecom-app/tests/checkout_complete.rs
---

## Decided
- `stored_value::refund` credits a gift card or store credit only for the part of this refund that the payment has not already put back.
- A completed refund that is later marked failed already reduced the spent balance. The retry records the new refund and leaves that balance alone.
- A later refund of a still-unpaid remainder still credits the card or credit, because the amount already put back is covered by the completed retry.

## Tried and ruled out
- Skipping a second credit only when credits already cover the whole capture. A partial 5.00 refund of an 18.00 capture left the balance above the capture, so a retry credited another 5.00.
- Treating the sum of credit events as money put back. A retry records a credit event even when the balance does not change, and event amounts must stay positive.

In the code:
- `crates/domains/ecom-pricing/src/stored_value.rs` `refund`
- `crates/ecom-app/tests/checkout_complete.rs` `failed_partial_stored_value_refund_can_be_retried`
