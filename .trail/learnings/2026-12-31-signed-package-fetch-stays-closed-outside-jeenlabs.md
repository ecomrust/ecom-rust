---
title: Signed package fetch stays closed outside tests
author: JeenLabs
date: 2026-12-31
branch: cursor/signed-plugin-install-22fb
id: l-d290599e
scope: repo
status: active
src: agent
touches:
  - crates/ecom-plugin-host/src/package.rs
  - crates/ecom-app/tests/plugin_install.rs
---

## Decided
- Loopback package fetch is available only with the `test-fetch` feature. Production builds omit `permit_loopback_package_fetch`, so a production URL or OCI install cannot fetch from a private address.
- `store_archive` accepts only a design-pattern plugin id and refuses a cache path that would leave `plugins.cache_dir`.
- The 32 MiB component limit applies to the file named by the manifest, including `payload.wasm`.
- OCI install hashes the downloaded blob against the layer digest, checks `Docker-Content-Digest` against the manifest body when that header is present, and records the digest of the installed blob.
- URL and OCI reads enforce the 64 MiB compressed limit while streaming chunks.
## Tried and ruled out
- Leaving a public process-wide loopback switch: a production install from `127.0.0.1` succeeded after that call.
- Applying the component size limit only to the path `component.wasm`: a larger `payload.wasm` was accepted.
## In the code:
- `crates/ecom-plugin-host/src/package.rs`
- `crates/ecom-app/tests/plugin_install.rs`
- `crates/ecom-plugin-host/tests/host.rs`
