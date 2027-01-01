---
title: Checkout refreshes cart totals before charging
author: JeenLabs
date: 2026-12-29
branch: cursor/taxes-and-totals-22fb
id: l-ddbd86ad
scope: repo
status: active
src: agent
touches:
  - "crates/domains/ecom-checkout/src/delivery.rs#refresh_totals"
  - "crates/domains/ecom-checkout/src/lib.rs#complete_as"
  - "crates/domains/ecom-pricing/src/tax.rs#matching_rates"
---

## Decided
- `refresh_totals` marks an editable cart stale and recalculates it before completion preflight and before a cart payment is created, because tax, promotion, and surcharge changes do not mark carts stale. Completed carts and carts held by a payment are skipped, so a retried completion still replays.
- `complete_as` reads the payment attempt before that refresh, so a sibling's decline during the refresh is still reported as `payment_failed`.
- `refresh_totals` joins a recalculation that is already pending, only the finished `fold` bumps `lock_version`, and a superseded `recalculate` returns once the newer version is done, so overlapping recalculations do not exhaust each other's retries.
- `matching_rates` appends the percentage to the rate name when `show_rate_in_label` is set, because the tax guest copies that name into the label. A malformed stored country code falls back to the market's default country in `taxes`.
## Watch out
- Each refresh stores new discount and tax line ids.
- Tests that count `for_cart` or `is_stale` calls during completion include the calls made by the refresh.
