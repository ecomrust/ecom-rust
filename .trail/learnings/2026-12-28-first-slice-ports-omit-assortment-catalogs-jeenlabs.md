---
title: First-slice ports omit assortment catalogs and keep marketplace ports unset
author: JeenLabs
date: 2026-12-28
branch: cursor/commerce-ports-22fb
id: l-aba64587
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - Cargo.toml
  - crates/ecom-kernel/src/lib.rs
---

## Decided
- `ecom-kernel` `Ports` registers store, publication, catalog_domain, inventory, pricing, cart, order, payment, customer, search, file, and provider_binding.
- `company` and `seller` stay `Option` and `None` until marketplace work.
- Omit `CatalogPort` and `TranslationPort` for this slice: checkout can run with a seeded delivery method inside checkout.
- Add a thin `FulfillmentPort` with `quote`, `requirements`, `finalize`, and `stock_lines` because cart completion quotes delivery and builds stock lines through that port.
- New domain crates copy the stores path-dependency set and do not depend on each other or `ecom-plugin-host`.

## Tried and ruled out
- Copying every method from the full ports design: later commerce-core methods need types this slice does not have, and empty stubs cannot implement them yet.

## In the code
- `crates/ecom-kernel/src/ports.rs`
- `crates/ecom-kernel/src/lib.rs`
- `crates/domains/ecom-catalog/Cargo.toml`
