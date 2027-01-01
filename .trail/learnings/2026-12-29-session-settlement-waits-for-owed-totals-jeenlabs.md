---
title: Session settlement waits for owed totals
author: JeenLabs
date: 2026-12-29
branch: cursor/taxes-and-totals-22fb
id: l-db45e4f6
scope: repo
status: active
src: agent
touches:
  - "crates/domains/ecom-payments/src/sessions.rs#settle"
  - "crates/domains/ecom-checkout/src/lib.rs#refuse_draft"
  - "crates/domains/ecom-checkout/src/delivery.rs#refresh_totals"
---

## Decided
- `refresh_totals` forces a recalculation without setting `totals_stale`, so that flag only means an edit left totals owed.
- Before settling a session, `settle_session` and `receive_webhook` call `CartPort::settle_totals`. `settle` returns `totals_owed` when an edit landed meanwhile, and callers retry and then answer `provider_unavailable`, which leaves the webhook unrecorded and retryable.
- `complete_once` never copies a cart with owed totals onto a draft. `refuse_draft` returns a session payment after a refusal that retrying cannot fix: a used-up or expired promotion, invalid totals, owed totals, or a payment that does not cover the draft. Doing this in `complete_once` covers both the webhook and shopper paths.
## Watch out
- A `cart_changed` from the shopper's `expected_total` keeps the payment.
