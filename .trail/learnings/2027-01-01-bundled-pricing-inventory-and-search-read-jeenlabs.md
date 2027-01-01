---
title: Bundled pricing inventory and search read core data without calling the host again
author: JeenLabs
date: 2027-01-01
branch: cursor/bundled-commerce-providers-22fb
id: l-5ea844c3
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-inventory/src/lib.rs
  - crates/domains/ecom-platform/src/lib.rs
  - crates/domains/ecom-pricing/src/lib.rs
  - crates/ecom-api/src/assembly.rs
  - crates/ecom-api/src/surfaces/store/mod.rs
  - crates/ecom-kernel/src/plugins.rs
  - crates/ecom-kernel/src/ports.rs
  - crates/ecom-plugin-host/build.rs
  - crates/ecom-plugin-host/src/imports.rs
---

## Decided
- The bundled pricing, inventory, and search guests call `core-services.resolve-prices`, `stock-levels`, and `search-products`. Those imports call `PricingPort::resolve_internal_prices`, `InventoryPort::stock_rows`, and `SearchPort::database_search`, so a host invoke cannot recurse into the same provider.
- Checkout quotes cart prices through `PricingPort::prices` in one batch and publishes the held transaction, because SQLite cannot open a second connection while that transaction is open.
- While SQLite holds a transaction, provider lookup and invoke skip `reload_installed`. A reload on the pool waits on the only connection and payment session complete then returns `provider_unavailable`.

## Tried and ruled out
- Calling `PricingPort::prices` from `resolve-prices`: the guest and the port called each other.
- Reloading installed plugins during a held SQLite checkout: `racing_webhooks_and_browser_settle_once` waited about 30 seconds and failed.

In the code: `crates/ecom-plugin-host/src/imports.rs`, `crates/ecom-kernel/src/plugins.rs`, `crates/domains/ecom-pricing/src/lib.rs`, `crates/domains/ecom-checkout/src/lib.rs`, `crates/ecom-plugin-host/src/lib.rs`.
