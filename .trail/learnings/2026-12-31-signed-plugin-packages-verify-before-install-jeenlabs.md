---
title: Signed plugin packages verify before install
author: JeenLabs
date: 2026-12-31
branch: cursor/signed-plugin-install-22fb
id: l-184adaad
scope: repo
status: active
src: agent
touches:
  - crates/ecom-plugin-host/src/package.rs
  - crates/ecom-app/src/lib.rs
---

## Decided
- A signed `.ecompkg` is a zstd ustar archive. The host checks size limits, sorted regular-file paths, `CHECKSUMS`, then an active `plugin_publisher_keys` row, `ed25519-dalek` `verify_strict`, the manifest publisher prefix, and the installed publisher on upgrade. The stored digest is the SHA-256 of `CHECKSUMS`. Bundled packages stay trusted by embedding and keep the component digest.
- `ecom plugin install` accepts a signed file, HTTPS URL, or `oci://` reference in development and production without `plugins.allow_unsigned`. Unsigned directory packages and unsigned archives still need development and `plugins.allow_unsigned`. Production refuses both.
- `plugins.trusted_keys` loads into `plugin_publisher_keys` at startup and before CLI install. Publisher `ecom` stays reserved for bundled plugins.
- URL and OCI fetches are HTTPS only and refuse private addresses. CLI install tests live in `crates/ecom-app/tests/` because they call `ecom_app::plugin_install`.
## Tried and ruled out
- Keeping production install limited to bundled ids after signatures exist: a signed third-party package could not install.
- Using the component hash as the signed-package digest: the design digest is the SHA-256 of `CHECKSUMS`.
## In the code:
- `crates/ecom-plugin-host/src/package.rs`
- `crates/ecom-app/src/lib.rs` `plugin_install`
- `crates/ecom-db/src/migrations/m20261231_000101_plugin_publisher_keys.rs`
