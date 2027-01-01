---
title: OCI install records the manifest digest
author: JeenLabs
date: 2026-12-31
branch: cursor/signed-plugin-install-22fb
id: l-5398ba40
scope: repo
status: active
src: agent
touches:
  - crates/ecom-plugin-host/src/package.rs
  - crates/ecom-app/tests/plugin_install.rs
---

## Decided
- An OCI install records the SHA-256 of the manifest body as `source_ref`. The layer blob is still hashed and must match the layer digest.
- A manifest response must include `Docker-Content-Digest`, and that header must match the manifest body. A missing header is refused.
## Tried and ruled out
- Recording the layer blob digest: the design records the resolved OCI manifest digest.
- Accepting a manifest response with no `Docker-Content-Digest`: the pull then has no registry digest to check.
## In the code:
- `crates/ecom-plugin-host/src/package.rs` `fetch_oci`
- `crates/ecom-app/tests/plugin_install.rs` `oci_records_manifest_digest`
- `crates/ecom-app/tests/plugin_install.rs` `oci_manifest_digest_header_required`
