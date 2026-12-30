---
title: Digital delivery waits for held funds and keeps its quote
author: JeenLabs
date: 2026-12-30
branch: cursor/digital-goods-and-pickup-22fb
id: l-7404650a
scope: repo
status: active
replaces: l-5af4a956
src: agent
touches:
  - crates/domains/ecom-fulfillment/src/digital.rs
  - crates/domains/ecom-fulfillment/src/fulfill.rs
  - crates/domains/ecom-fulfillment/src/quoting.rs
  - crates/domains/ecom-orders/src/lib.rs
  - crates/domains/ecom-checkout/src/delivery.rs
  - crates/ecom-app/src/lib.rs
---

## Decided
- Digital lines get a separate, automatically selected delivery rate and fulfillment, so a mixed order still ships its physical items through the usual records.
- `FulfillmentPort::requirements` reports `ship_address_required` and `delivery_method_required`, so checkout no longer assumes every cart ships.
- One download link covers a line and an asset, and its click limit scales with the quantity bought, because one row per unit could create a million rows.
- Download tokens are recomputed from `Ports::token_pepper` and a stored nonce, so jobs and the API show the same link without storing a bearer secret.
- Digital delivery uses `OrderState::funds_held`, which leaves out pending offline payments, because an offline promise is not money. `refresh_payment_status` enqueues `fulfillment.auto_fulfill` once funds are held, so capture, webhook, and stored value settlements all deliver.
- `delivery_rates.fulfillment_type` and the digital lines in `delivery_rates.metadata` record what was quoted. Orders are fulfilled from that snapshot, so a later staff edit cannot strand a cart that already holds a payment. `keeps_quote` only waives missing-destination codes when the snapshot covers every line.
- Digital fulfillments skip inventory, because a product switched back to physical would otherwise consume or demand stock.

## In the code:
- `crates/domains/ecom-fulfillment/src/digital.rs`
- `crates/domains/ecom-fulfillment/src/quoting.rs`
- `crates/domains/ecom-orders/src/lib.rs`
