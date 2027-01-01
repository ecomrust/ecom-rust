---
title: Plugin build packs locale files into the signed archive
author: JeenLabs
date: 2027-01-01
branch: cursor/plugin-authoring-and-management-22fb
id: l-a071ebef
scope: repo
status: active
src: agent
touches:
  - crates/ecom-app/tests/plugin_sandbox.rs
  - crates/ecom-plugin-host/src/authoring.rs
  - plugins/acme.desk/dist/acme.desk-1.0.0.ecompkg
---

## Decided
- `ecom plugin build` copies `locales/` into the signed `.ecompkg`, because the installable package is that archive and a directory `plugin.toml` is not what a later install reads.
- The acme.desk fixture archive is signed with `keys/acme-2026-01.sec`, publisher `acme`, key id `acme-2026-01`. Production startup still loads only operator-listed public keys.

## In the code:
- `crates/ecom-plugin-host/src/authoring.rs` `plugin_build`
- `plugins/acme.desk/dist/acme.desk-1.0.0.ecompkg`
