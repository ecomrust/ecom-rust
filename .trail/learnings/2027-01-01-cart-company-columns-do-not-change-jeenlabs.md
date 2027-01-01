---
title: Cart company columns do not change stock lock order
author: JeenLabs
date: 2027-01-01
branch: cursor/company-memberships-22fb
id: l-5b35c196
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-checkout/src/lib.rs
---

## Decided
- Adding `company_id` and `po_number` to the cart `SELECT` in `read_body` does not change stock-level locking. The statement still reads the cart row, including the existing `preferred_stock_location_id`, and stock writers keep locking levels by ascending `(variant_id, level_id)`.

## Tried and ruled out
- Treating a cart read of `preferred_stock_location_id` as a stock-level lock: that read takes no stock-level lock, so the deadlock order from locking the default location first does not apply.

## In the code
- `crates/domains/ecom-checkout/src/lib.rs` `read_body`
