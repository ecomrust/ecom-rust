---
title: Flexible CSV reading cannot see an unclosed quote
author: JeenLabs
date: 2026-12-30
branch: cursor/csv-import-export-22fb
id: l-9d160f02
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-platform/src/csv.rs
  - crates/domains/ecom-platform/tests/csv.rs
---

## Decided
- Uneven cell counts stay readable so one bad row fails alone. An open quote is a separate check, because flexible reading otherwise folds every later line into that field and the import finishes with those rows gone.
- That check skips a leading UTF-8 BOM, matching the CSV reader. A quote right after the BOM still opens a field.
- A closing quote with no delimiter after it still ends the field. The file may end there.
- The stored row keeps `_cells` for processing. The mapping sample and the row list leave that key out, since it is not a column from the file.

## Tried and ruled out
- Relying on the CSV reader error for an open quote: flexible mode returns the rest of the file as one field instead of an error.

In the code: `crates/domains/ecom-platform/src/csv.rs`, `crates/domains/ecom-platform/tests/csv.rs`.
