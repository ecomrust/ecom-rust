---
title: Fresh Host reloads bundled plugin bytes from the registry
author: JeenLabs
date: 2026-12-28
branch: cursor/offline-payment-plugin-22fb
id: l-cf43cf39
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-catalog/src/lib.rs
  - crates/domains/ecom-catalog/src/sql.rs
  - crates/domains/ecom-identity/src/access.rs
  - crates/domains/ecom-identity/src/credentials.rs
  - crates/domains/ecom-identity/src/setup.rs
  - crates/domains/ecom-identity/src/tokens.rs
  - crates/domains/ecom-identity/tests/login.rs
  - crates/domains/ecom-identity/tests/setup.rs
  - crates/domains/ecom-inventory/src/lib.rs
  - crates/domains/ecom-pricing/src/lib.rs
---

## Decided
- Install writes only registry rows (`digest`, `storage_key`) and caches component bytes on that `Host`. A later `Host::new` on the same database starts with an empty map, so payment invoke returned `plugin_unavailable` after the installing host was dropped.
- `Host::reload_installed` reads active bundled registry rows and fills the cache from `BUNDLED_PAYMENTS_WASM` / `BUNDLED_TAX_WASM` already in the binary. It checks the stored digest against those bytes. Invoke still compiles and instantiates per call.
- `serve()` builds a fresh `Host` and reloads installed bundled plugins. Payment invoke also reloads when the cache misses, so a new `Host` can charge without a separate boot hook.
## Tried and ruled out
- Keeping bytes only on the installing `Host`: CLI install and `serve()` are different processes, and `serve()` always constructs a new `Host`.
- Persisting package bytes in this slice: the registry stores a digest, and bundled wasm is already compiled into the binary.
## Watch out
- Directory fixtures installed with `install_package` are not bundled, so a fresh `Host` cannot reload them. Production install still accepts only bundled `ecom.tax` and `ecom.payments`.
## In the code
- `crates/ecom-plugin-host/src/lifecycle.rs`
- `crates/ecom-plugin-host/src/lib.rs`
- `crates/ecom-app/src/lib.rs`
- `crates/ecom-plugin-host/tests/payments.rs`
