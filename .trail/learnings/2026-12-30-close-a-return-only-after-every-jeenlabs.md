---
title: Close a return only after every unit is received and settled
author: JeenLabs
date: 2026-12-30
branch: cursor/returns-22fb
id: l-989ee4a5
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-fulfillment/src/returns.rs
  - crates/domains/ecom-payments/src/lifecycle.rs
  - crates/ecom-api/src/surfaces/admin/returns.rs
  - crates/ecom-api/tests/returns.rs
  - crates/ecom-app/tests/checkout_complete.rs
---

Refunding the received share used to close the return, so the remaining units could not be received. Settlement also compared refund ids, which hid an earlier failed refund in a split payment. Each reserve now stamps one refund attempt on its refund rows, and the completed event carries only that settlement amount.

In the code:
- crates/domains/ecom-fulfillment/src/returns.rs refund_settled
- crates/domains/ecom-payments/src/lifecycle.rs reserve_refunds
- crates/ecom-api/src/surfaces/admin/returns.rs returns_create
