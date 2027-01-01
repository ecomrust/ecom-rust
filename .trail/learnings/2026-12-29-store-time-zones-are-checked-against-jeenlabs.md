---
title: Store time zones are checked against a bundled IANA list
author: JeenLabs
date: 2026-12-29
branch: cursor/commerce-core-foundation-22fb
id: l-f890f5ff
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - Cargo.toml
  - crates/domains/ecom-stores/Cargo.toml
  - crates/domains/ecom-stores/src/lib.rs
  - crates/ecom-api/tests/settings.rs
---

## Decided
- Validate store time zones with `chrono-tz` pinned exactly and with default features off, so validation does not depend on host tzdata and accepts UTC and IANA aliases such as `Asia/Calcutta` that browsers list.
- Trim every incoming string setting once in `save_admin_store`, then validate and store that same value, so a padded value is never saved after passing validation.

## Tried and ruled out
- Checking for a file under `/usr/share/zoneinfo`: it fails on hosts without tzdata, accepts non-zone files such as `leapseconds`, and misses aliases that some distributions strip.

## In the code
- `crates/domains/ecom-stores/src/lib.rs` `valid_timezone`, `save_admin_store`
- `Cargo.toml` `chrono-tz`
