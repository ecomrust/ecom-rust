---
title: Company depth tests must insert a child with a parent
author: JeenLabs
date: 2027-01-01
branch: cursor/b2b-schema-22fb
id: l-234d4216
scope: repo
status: active
src: agent
touches:
  - crates/ecom-db/tests/migrate_b2b.rs
  - crates/ecom-db/src/migrations/m20270101_000104_b2b.rs
---

## Decided
- Prove `companies.depth` is at most 5 by inserting a parent company, then a child with that parent and `depth` 6, and asserting the insert fails. A root with `depth` 6 already fails the root CHECK `parent_id IS NOT NULL OR (kind = 'company' AND depth = 1 AND root_id = id)`, so that insert still fails if the depth CHECK is removed.

## Tried and ruled out
- Inserting a root company with `parent_id` null and `depth` 6 as the depth proof: the root CHECK rejects it even without `CHECK (depth >= 1 AND depth <= 5)`.

## Watch out
- Keep the root-division case. It covers a different CHECK from the depth limit.

In the code:
- `crates/ecom-db/tests/migrate_b2b.rs` `company_root_and_depth_are_constrained`
- `crates/ecom-db/src/migrations/m20270101_000104_b2b.rs` `create_companies`
