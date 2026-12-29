---
title: Plugin host imports are gated by manifest capabilities and served through core services
author: JeenLabs
date: 2026-12-29
branch: cursor/plugin-host-imports-22fb
id: l-c2a309a4
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - Cargo.toml
  - crates/ecom-app/src/config.rs
  - crates/ecom-app/src/lib.rs
  - crates/ecom-kernel/Cargo.toml
  - crates/ecom-kernel/src/lib.rs
  - crates/ecom-kernel/src/plugins.rs
  - crates/ecom-kernel/src/ports.rs
  - crates/ecom-plugin-host/Cargo.toml
  - crates/ecom-plugin-host/build.rs
---

## Decided
- `http.send` needs a matching `capabilities.http` host and HTTPS, resolves DNS once, refuses non-public addresses, pins the address, and refuses redirects. Only `plugins.dev_http_overrides` in development rewrites a host to a local mock.
- `config.binding-secret` returns only keys listed in the calling provider's `secrets`, looked up for that plugin, provider, and owner. Secrets read during a call are redacted from its errors, and outbound failures use fixed messages because transport errors can include URLs.
- `core-services.tax-rates` needs `core_services = ["tax"]`. `core-services.smtp-send` is limited to email delivery providers; `smtp = ["mail.smtp"]` with an empty message host uses the installation relay or the development sink.
- Context and HMAC imports have no capability in the design, so every provider call may use them. Other imports return `denied`, or trap when their signature cannot carry an error.
- The server attaches `PortServices`, so later domains serve tax rates through `PricingPort::tax_rates_for` and secrets through `ProviderBindingPort::binding_secret`. Test hosts attach their own with `Plugins::attach_core_services`.

## In the code:
- `crates/ecom-plugin-host/src/imports.rs`
- `crates/ecom-plugin-host/src/outbound.rs`
- `crates/ecom-kernel/src/plugins.rs`
- `crates/ecom-app/src/config.rs`
