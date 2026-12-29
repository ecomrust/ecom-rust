---
title: "A partial shipment is marked on the fulfillment's metadata"
author: JeenLabs
date: 2026-12-29
branch: cursor/order-fulfillment-22fb
id: l-5f658ef6
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-fulfillment/src/fulfill.rs
---

## Decided
- `split_off` sets `partially_shipped` in the shipped fulfillment's `metadata`. After the split the record holds only the shipped units, so `repeats` needs that mark to refuse a later request that names no items.

## Watch out
- Keep `fulfillments.metadata` internal or move this mark to its own column before clients can write metadata.

## In the code:
- `crates/domains/ecom-fulfillment/src/fulfill.rs`: `split_off`, `repeats`
