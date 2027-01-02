---
title: Nested guest wasm builds must not inherit a host target dir
author: Cursor
date: 2027-01-01
branch: cursor/company-trade-cart-22fb
id: l-440802ad
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-catalog/src/browse.rs
  - crates/domains/ecom-catalog/src/csv.rs
  - crates/domains/ecom-catalog/src/lib.rs
  - crates/domains/ecom-catalog/src/media.rs
  - crates/domains/ecom-catalog/src/sql.rs
  - crates/domains/ecom-checkout/src/delivery.rs
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-checkout/src/purchase.rs
  - crates/domains/ecom-checkout/src/sql.rs
  - crates/domains/ecom-checkout/src/stored_value.rs
---

## Decided
- Leave `CARGO_TARGET_DIR` unset when compiling this workspace. The plugin-host build script looks for `ecom_tax.wasm` under `plugins/ecom.tax/target/wasm32-wasip2/release/`. A host `CARGO_TARGET_DIR` sends that guest output elsewhere, and the host build fails even though the guest compile succeeded.

## Tried and ruled out
- Pointing `CARGO_TARGET_DIR` at the shared checkout target to reuse a warm cache: the nested guest build wrote `ecom_tax.wasm` into that shared target, and `crates/ecom-plugin-host/build.rs` panicked because the plugin target path was empty.

## In the code
- `crates/ecom-plugin-host/build.rs` `build_guest`
