---
title: Marketplace port methods stay on the first-slice Uuid surface
author: Cursor
date: 2027-01-02
branch: cursor/marketplace-ports-22fb
id: l-a780a03a
scope: repo
status: active
src: agent
touches:
  - crates/domains/ecom-catalog/src/csv.rs
  - crates/domains/ecom-catalog/src/lib.rs
  - crates/domains/ecom-checkout/src/lib.rs
  - crates/domains/ecom-fulfillment/tests/delivery.rs
  - crates/domains/ecom-fulfillment/tests/delivery/fulfill.rs
  - crates/domains/ecom-fulfillment/tests/delivery/returns.rs
  - crates/domains/ecom-inventory/src/lib.rs
  - crates/domains/ecom-orders/src/lib.rs
  - crates/domains/ecom-platform/src/email.rs
  - crates/domains/ecom-pricing/src/lib.rs
---

## Decided
- Keep `SellerPort` and the new sibling methods on the current kernel port shape: `Uuid` ids, string money, and `TenantContext` plus `Ports` for webhook handling. The design document uses `Id<T>` and `WorkflowCtx`, which this kernel does not have, so copying those signatures fails to compile.
- Give new sibling methods default bodies that return `port_unimplemented`, because every existing adapter would otherwise fail to compile before those domains implement the calls.
- Implement `PricingPort::move_adjustments` on the pricing adapter as unimplemented, because the trait method has no default and the adjustment move itself is later work.
- Leave `PurchaseView.lines` empty and `LineBody.seller_id` unset on current loads, because cart line insert and seller copy are later checkout work and filling them now would change placement.
- `InventoryPort::ensure_default_location` now takes an optional seller and a name. Store callers pass `None`, because the store location path must keep working. A seller id returns unimplemented, because using the store location for a seller would mix stock.
- Store admin roles receive the marketplace store keys, because fresh setup serializes `FOUNDATION_ADMIN_KEYS` onto the owner role. Seller-audience keys are catalogued and are not granted to the store admin role, because those keys belong to seller sessions.

## Tried and ruled out
- Copying the full design signatures: `Id` and `WorkflowCtx` are not in this kernel, and past port work kept the first-slice types.
- Changing only trait declarations: existing adapters and struct literals fail to compile.

## In the code:
- `crates/ecom-kernel/src/ports.rs`
- `crates/ecom-kernel/src/permissions.rs`
- `crates/domains/ecom-pricing/src/lib.rs`
- `crates/domains/ecom-inventory/src/lib.rs`
