---
title: Money parse rejects extra currency decimals while JSON still allows four storage places
author: JeenLabs
date: 2026-12-29
branch: cursor/commerce-core-foundation-22fb
id: l-cd229a32
scope: repo
status: active
src: agent
touches:
  - crates/ecom-db/src/dialect.rs
  - crates/ecom-types/src/lib.rs
  - crates/ecom-types/src/money.rs
  - crates/ecom-types/tests/money.rs
---

## Decided
- `Money::parse` wraps canonical parsing and then rejects a scale above the currency exponent, so USD cannot take three places even though storage allows four.
- JSON deserialize still accepts up to four places through `Money::new`, keeping the existing wire contract.
- Database binds should go through `bound_money_amount`, which checks `Money` range rather than `DbDecimal` scale alone.

## Tried and ruled out
- Making `Money::parse` accept the same four storage places as deserialize: the plan requires rejecting scale above the currency exponent.

## In the code
- `crates/ecom-types/src/money.rs` `Money::parse`, deserialize
- `crates/ecom-db/src/dialect.rs` `bound_money_amount`
