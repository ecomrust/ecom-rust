---
title: Plugin screens are served only from the sandbox host
author: JeenLabs
date: 2027-01-01
branch: cursor/plugin-authoring-and-management-22fb
id: l-d7a9667e
scope: repo
status: active
src: agent
touches:
  - crates/ecom-app/Cargo.toml
  - crates/ecom-app/src/config.rs
  - crates/ecom-app/src/lib.rs
  - crates/ecom-app/src/portals.rs
  - crates/ecom-plugin-host/src/management.rs
  - plugins/acme.desk/ui/contributions.json
  - ui/ecom-dashboard-core/src/routes.rs
  - ui/ecom-dashboard-core/src/tests.rs
---

## Decided
- A request whose Host is under `portals.sandbox_origin` serves only a plugin screen file. The portal CSP `frame-src` includes that origin, and `plugin_ui` omits screens when the origin is unset, because a screen framed on the portal origin would share the staff session.
- Production startup loads only operator-listed `plugins.trusted_keys`. The fixture public key is added by tests that install the signed archive.

## In the code:
- `crates/ecom-app/src/portals.rs`
- `crates/ecom-app/src/config.rs`
- `plugins/acme.desk/dist/acme.desk-1.0.0.ecompkg`
