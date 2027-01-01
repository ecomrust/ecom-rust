---
title: Checkout keeps a requirement returned by a plugin it just probed
author: JeenLabs
date: 2027-01-01
branch: cursor/plugin-failure-policy-22fb
id: l-8cada228
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/ecom-app/tests/checkout_complete.rs
---

## Decided
- Keep every checkout requirement the host returns. A successful half-open probe can return `acme.desk.desk_required` after checkout loaded an enabled list that omitted the still-suspended plugin. `complete` must still refuse the order while that requirement remains.

## Tried and ruled out
- Keeping only requirement codes whose plugin was in the enabled list loaded before the probe: the recovered desk requirement was dropped, and checkout looked ready to place the order.

In the code: `crates/domains/ecom-checkout/src/lib.rs` (`evaluate`).
