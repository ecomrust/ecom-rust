---
title: Tax quotes are stored only on the inputs they used
author: JeenLabs
date: 2026-12-29
branch: cursor/taxes-and-totals-22fb
id: l-30a0161b
scope: repo
status: active
src: agent
touches:
  - "crates/domains/ecom-checkout/src/totals.rs#recalculate"
  - "crates/domains/ecom-checkout/src/totals.rs#tax_inputs"
---

## Decided
- Overlapping `recalculate` runs share one `lock_version`, so before `store_taxes` the second transaction rebuilds `tax_inputs` and retries when the request, discounts, fees, delivery, or tax categories differ.
- Discount ids are left out of that comparison because every run stores new ones. Fee ids stay in, because tax lines point at them.
## Watch out
- `recalculate` checks delivery staleness in both transactions, so tests counting `is_stale` calls during completion see three calls from the refresh.
