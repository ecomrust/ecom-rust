---
title: Keep a return received until its refunds settle in full
author: JeenLabs
date: 2026-12-30
branch: cursor/returns-22fb
id: l-1c9019e3
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-fulfillment/src/returns.rs
  - crates/domains/ecom-fulfillment/tests/delivery/returns.rs
  - crates/domains/ecom-payments/src/lib.rs
  - crates/domains/ecom-payments/src/lifecycle.rs
  - crates/domains/ecom-pricing/src/stored_value.rs
  - crates/ecom-api/src/surfaces/store/returns.rs
  - crates/ecom-api/tests/returns.rs
  - crates/ecom-app/tests/checkout_complete.rs
  - crates/ecom-kernel/src/ports.rs
---

A partial return refund used to mark the return refunded, so the unpaid remainder could not be refunded. Store-credit return refunds also ignored payment refunds already made. Failed refunds stayed linked to the return, so a successful retry still read as failed. Refunds now cannot clear return_id because refunds require originator_type and return_id together.

In the code:
- crates/domains/ecom-fulfillment/src/returns.rs prepare_refund and refund_settled
- crates/domains/ecom-payments/src/lifecycle.rs refund_room
- crates/ecom-api/src/surfaces/store/returns.rs returns_index
