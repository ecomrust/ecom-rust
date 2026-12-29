---
title: Recalculation writes totals in one transaction
author: JeenLabs
date: 2026-12-29
branch: cursor/taxes-and-totals-22fb
id: l-3a2072c5
scope: repo
status: active
replaces: l-30a0161b
src: agent
touches:
  - "crates/domains/ecom-checkout/src/totals.rs#recalculate"
  - "crates/domains/ecom-checkout/src/lib.rs#complete_as"
---

## Decided
- `recalculate` rolls back its first transaction and writes discounts, fees, and tax together in the second. A payment session settling during the tax quote therefore compares against the cart's finished total, and a paid cart is never left with half-computed rows.
- The second transaction recomputes the adjustments and retries when `TaxInputs` changed. Discount ids are ignored, and tax lines on a newly created fee are remapped to the fee id stored then.
- `complete_with_payment` skips `refresh_totals`, because the session payment pays the total the session was opened with.
- `checkout_blockers` excuses `delivery_unavailable` only for a stale delivery quote, so stale totals do not hide a real delivery blocker.
## Watch out
- `recalculate` checks delivery staleness in both transactions, so tests counting `is_stale` calls during completion see three calls from the refresh.
