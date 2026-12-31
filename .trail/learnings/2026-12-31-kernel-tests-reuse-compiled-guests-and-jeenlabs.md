---
title: Kernel tests reuse compiled guests and migrated templates
author: JeenLabs
date: 2026-12-31
branch: cursor/kernel-test-speed-a96d
id: l-d7fcd1a5
scope: repo
status: active
src: agent
touches:
  - crates/ecom-plugin-host/src/runtime.rs
  - crates/ecom-test-support/src/lib.rs
  - crates/ecom-db/src/migrations/mod.rs
  - ".github/workflows/ci.yml"
---

## Decided
- Runtime enables Wasmtime's disk compilation cache so later nextest processes reuse Cranelift output for the same engine config and component bytes. Install still compiles through Component::from_binary and still runs self_test. The compile counter still increments.
- TestDb migrates one SQLite file and one PostgreSQL database named ecom_test_template, then copies or CREATE DATABASE TEMPLATE for each test. Tests that need an empty schema still create their own databases.
- Kernel CI installs the pinned cargo-nextest binary, turns debug info off, caches guest target directories, builds one nextest archive, and runs the unit, dialect, and isolation jobs from that archive.

## Tried and ruled out
- Counting stores with SELECT count(*) outside a tenant transaction: PostgreSQL FORCE ROW LEVEL SECURITY hides those rows, so the clone isolation check uses list_store_ids.

## Watch out
- CREATE DATABASE TEMPLATE needs no sessions on the template. The bootstrap advisory lock stays held across template setup and the clone.
- A copied SQLite template must be checkpointed first. The stamp file records the migration set.
