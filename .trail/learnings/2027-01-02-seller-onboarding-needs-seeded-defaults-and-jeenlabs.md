---
title: Seller onboarding needs seeded defaults and stored package types
author: JeenLabs
date: 2027-01-02
branch: cursor/marketplace-onboarding-22fb
id: l-75b34384
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-catalog/src/lib.rs
  - crates/domains/ecom-fulfillment/src/digital.rs
  - crates/domains/ecom-fulfillment/src/lib.rs
  - crates/domains/ecom-fulfillment/src/sql.rs
  - crates/domains/ecom-identity/src/sellers.rs
  - crates/domains/ecom-inventory/src/lib.rs
  - crates/domains/ecom-marketplace/src/ports.rs
  - crates/domains/ecom-marketplace/src/requirements.rs
  - crates/domains/ecom-marketplace/src/sellers.rs
  - crates/domains/ecom-marketplace/src/submissions.rs
---

## Decided
- Seed marketplace defaults from admin setup when `settings.marketplace` is on, and again from seller create, because `ecom-identity` cannot call `ecom-marketplace` without a crate cycle. `consume_setup` stays in identity.
- Store package types in `package_types` and seed a default with positive length, width, height, and weight. The default `package_type` requirement reads that row. A seller default is created with the seller.
- Keep seller stock locations from the store default lookup with `seller_id IS NULL`. The plugin default location stays the store location.
- Store invitation tokens as `token_ciphertext` so admin acceptance links can be rebuilt. The digest alone cannot recover the token.

## Tried and ruled out
- Leaving `package_type` required with `default_package_type` always returning none. The default checklist could only finish through a staff waiver.
- Raising the digital-asset cap with the private upload cap. Digital assets stay at 6 MiB through `DIGITAL_MAX_BYTES`.

## Watch out
- SQLite returns package dimensions as integers. Read them as `i64` as well as decimals.
- `marketplace.ensure_defaults` no-ops when the seller port is unset, which is how the server represents the marketplace feature being off.

In the code: `crates/ecom-api/src/surfaces/admin/auth.rs`, `crates/domains/ecom-marketplace/src/requirements.rs`, `crates/domains/ecom-fulfillment/src/packages.rs`, `crates/domains/ecom-inventory/src/lib.rs`, `crates/domains/ecom-identity/src/sellers.rs`, `crates/ecom-app/src/lib.rs`.
