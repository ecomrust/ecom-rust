---
title: Template stamp hashes migration bodies
author: JeenLabs
date: 2026-12-31
branch: cursor/kernel-test-speed-a96d
id: l-33ba12f9
scope: repo
status: active
src: agent
touches:
  - crates/ecom-db/src/migrations/mod.rs
  - crates/ecom-test-support/src/lib.rs
  - crates/ecom-db/tests/migrate.rs
---

## Decided
- migration_stamp is a SHA-256 of every compiled migration source, including mod.rs. A body edit changes the stamp even when the migration count and names stay the same.
- The SQLite template stamp file and the PostgreSQL template both store that hash. PostgreSQL keeps it with COMMENT ON DATABASE and reads it with shobj_description, because obj_description returns null for shared database comments.
- changed_migration_rebuilds_the_template plants a stale table, writes the old count-and-name stamp, and checks that the next clone does not inherit that table.

## Tried and ruled out
- Reading the PostgreSQL template stamp with obj_description: on PostgreSQL 18 that function returned null for database comments, so every TestDb treated the template as stale and rebuilt it.

## Watch out
- A template whose stored stamp is only the migration count and last name must be rebuilt.
- CREATE DATABASE TEMPLATE still needs the bootstrap advisory lock held, and a copied SQLite template still needs a WAL checkpoint first.
