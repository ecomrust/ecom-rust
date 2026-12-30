---
title: Show the full return value until units are received
author: JeenLabs
date: 2026-12-30
branch: cursor/returns-22fb
id: l-166be2d9
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-fulfillment/src/returns.rs
  - crates/domains/ecom-pricing/src/stored_value.rs
  - crates/ecom-app/tests/checkout_complete.rs
---

Counting only received units made a requested return show a refund total of 0.00, because every line still had received_quantity 0. Before receipt the return counts each line in full. After receipt it counts only received units. A gift-card refund that already restored the card can be retried without crediting the card twice, because the spent balance was already put back.

In the code:
- crates/domains/ecom-fulfillment/src/returns.rs load and prepare_refund
- crates/domains/ecom-pricing/src/stored_value.rs refund
