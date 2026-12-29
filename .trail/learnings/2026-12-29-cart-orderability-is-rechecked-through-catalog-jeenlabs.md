---
title: Cart orderability is rechecked through catalog ports on the cart transaction
author: JeenLabs
date: 2026-12-29
branch: cursor/purchase-details-api-22fb
id: l-fa785fb8
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-catalog/src/browse.rs
  - crates/domains/ecom-catalog/src/lib.rs
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-checkout/src/purchase.rs
  - crates/domains/ecom-checkout/src/sql.rs
  - crates/domains/ecom-identity/src/setup.rs
  - crates/domains/ecom-orders/src/lib.rs
  - crates/domains/ecom-payments/src/lib.rs
  - crates/ecom-api/src/error.rs
  - crates/ecom-api/src/lib.rs
---

## Decided
- One check, `orderable_variants`, decides whether a variant can be added, raised, or completed. It reads the catalog, publication and pricing ports on the cart's transaction and takes no catalog locks, so checkout stays out of the catalog lock order.
- `CatalogDomainPort::purchasable` reports only live variants of active products. Stock stays with the inventory calculation.
- `POST /carts/{id}/payments` drops a client `provider_data` field because the bundled provider treats it as a test hook. Tests seed an unknown outcome with `ecom_payments::create_for_cart`.
- Option value edits judge duplicates by the resulting labels, since a relabeled value keeps its internal name.

## In the code:
- `crates/domains/ecom-checkout/src/lib.rs` `orderable_variants`, `evaluate`
- `crates/domains/ecom-catalog/src/lib.rs` `purchasable`, `update_option_type`
- `crates/ecom-app/tests/checkout_complete.rs` `pay`
