---
title: Production plugin install refuses unsigned directory packages
author: JeenLabs
date: 2026-12-28
branch: cursor/plugin-host-install-22fb
id: l-70fa2ac3
scope: repo
status: active
src: agent
touches:
  - crates/ecom-app/src/config.rs
  - crates/ecom-app/src/lib.rs
  - crates/ecom-plugin-host/src/lib.rs
  - crates/ecom-plugin-host/tests/host.rs
---

## Decided
- Production plugin install accepts only bundled `ecom.tax`. A directory package is unsigned until signatures exist, and unsigned packages load only when `mode` is `development` and `plugins.allow_unsigned` is true.
- `Host::install` refuses any source other than bundled `ecom.tax`. Host tests that need a directory fixture call `install_package` directly.
## Tried and ruled out
- Letting the CLI install any directory with `plugin.toml` and `component.wasm`: production installed unsigned `acme.reviews`.
## In the code:
- `crates/ecom-app/src/lib.rs` `plugin_install`
- `crates/ecom-plugin-host/src/lib.rs` `Host::install`
- `crates/ecom-app/src/config.rs` `plugins.allow_unsigned`
