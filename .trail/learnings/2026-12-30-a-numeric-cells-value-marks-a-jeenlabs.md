---
title: A numeric _cells value marks a short CSV row
author: JeenLabs
date: 2026-12-30
branch: cursor/csv-import-export-22fb
id: l-3fb7b4f2
scope: repo
status: active
replaces: l-9d160f02
src: agent
touches:
  - crates/domains/ecom-platform/src/csv.rs
  - crates/domains/ecom-platform/tests/csv.rs
---

## Decided
- Uneven cell counts stay readable so one bad row fails alone. An open quote is a separate check, because flexible reading otherwise folds every later line into that field and the import finishes with those rows gone.
- That check skips a leading UTF-8 BOM, matching the CSV reader. A quote right after the BOM still opens a field.
- A closing quote with no delimiter after it still ends the field. The file may end there.
- A short or extra-cell row stores `_cells` as the cell count, which is a number. Staff views drop that key only when the value is a number. A file column named `_cells` is stored as a string and stays in the mapping sample and the row list.

## Tried and ruled out
- Relying on the CSV reader error for an open quote: flexible mode returns the rest of the file as one field instead of an error.
- Dropping every `_cells` key from the sample and the row list: a real column of that name then disappeared from mapping.

In the code: `crates/domains/ecom-platform/src/csv.rs`, `crates/domains/ecom-platform/tests/csv.rs`.
