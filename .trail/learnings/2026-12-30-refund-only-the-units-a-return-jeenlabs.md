---
title: Refund only the units a return has received
author: JeenLabs
date: 2026-12-30
branch: cursor/returns-22fb
id: l-0288378a
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-fulfillment/src/returns.rs
  - crates/ecom-app/tests/checkout_complete.rs
---

A return line with nothing received used to count its full quantity in the refund total, because the refund share fell back to the requested quantity when received_quantity was 0. Receiving one line of a two-line return then refunded the line that had not arrived.

In the code:
- crates/domains/ecom-fulfillment/src/returns.rs line_value
- crates/ecom-app/tests/checkout_complete.rs two_line_return_refunds_only_received_lines
