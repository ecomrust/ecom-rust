---
title: Admin portal assets must live under assets and be referenced from /admin/assets
author: JeenLabs
date: 2026-12-29
branch: cursor/portal-framework-22fb
id: l-7e892ac0
scope: repo
status: active
src: agent
touches:
  - ".github/workflows/ci.yml"
  - Cargo.lock
  - crates/ecom-app/Cargo.toml
  - crates/ecom-app/src/config.rs
  - crates/ecom-app/src/lib.rs
---

## Decided
- The kernel serves an admin build from `portals.admin_dir`, reading `index.html` at its root and web files only from its `assets/` subdirectory. Every other `/admin/*` path falls back to `index.html`, so portal builds must reference files as `/admin/assets/<name>`. A default Trunk output with files beside `index.html` would otherwise load HTML in place of scripts.
- Assets are copied into memory once at startup and unknown extensions and symlinks are skipped, so request paths can never reach other files on disk.

## Watch out
- Do not set `CARGO_TARGET_DIR` to the workspace `target/`: the plugin host build script's nested cargo inherits it and waits forever on the outer build lock.

## In the code:
- `crates/ecom-app/src/portals.rs`
- `crates/ecom-app/tests/admin_assets.rs`
- `ECOM_PORTALS__ADMIN_DIR`
