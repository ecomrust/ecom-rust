//! Stock leaving an order's allocation when its fulfillment ships or is canceled.

use std::collections::BTreeMap;

use ecom_kernel::Tx;
use ecom_kernel::ports::dto::{StockLine, WorkflowError};
use uuid::Uuid;

use crate::sql::{args, exec, get, one};
use crate::{
    bump_allocated, ensure_default_location, level_id, lock_in_order, order_allocated, tracked,
};

fn short() -> WorkflowError {
    WorkflowError::new("insufficient_stock", "not enough stock")
}

/// Release the order's allocation for `items`, and with `ship` also take them off hand.
pub(crate) async fn consume(
    tx: &mut Tx,
    order: Uuid,
    fulfillment: Uuid,
    items: &[StockLine],
    ship: bool,
) -> Result<(), WorkflowError> {
    let items = tracked(tx, items).await?;
    let mut wanted: BTreeMap<(Uuid, Uuid), i32> = BTreeMap::new();
    for item in &items {
        if item.quantity <= 0 {
            return Err(WorkflowError::new(
                "validation_error",
                "quantity is invalid",
            ));
        }
        let location = match item.location_id {
            Some(location) => location,
            None => ensure_default_location(tx).await?,
        };
        let Some(level) = level_id(tx, item.variant_id, location).await? else {
            if ship {
                return Err(short());
            }
            continue;
        };
        let total = wanted.entry((item.variant_id, level)).or_default();
        *total = total.checked_add(item.quantity).ok_or_else(|| {
            WorkflowError::new("quantity_overflow", "stock quantity is too large")
        })?;
    }
    lock_in_order(tx, wanted.keys().copied().collect()).await?;
    for ((_, level), quantity) in wanted {
        let allocated = order_allocated(tx, order, level).await?;
        let released = allocated.min(quantity);
        if ship {
            let row = one(
                tx,
                "SELECT count_on_hand, allocated_count FROM stock_levels \
                 WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
                args![level],
            )
            .await?
            .ok_or_else(short)?;
            let on_hand: i32 = get(&row, "count_on_hand")?;
            let held: i32 = get(&row, "allocated_count")?;
            // Units allocated to other orders stay on hand for them.
            let others = (held - allocated).max(0);
            if on_hand - others < quantity {
                return Err(short());
            }
            exec(
                tx,
                "UPDATE stock_levels SET count_on_hand = count_on_hand - $3, updated_at = now() \
                 WHERE store_id = $1 AND id = $2",
                args![level, quantity],
            )
            .await?;
            crate::ledger::fulfillment(tx, level, "shipped", quantity, order, fulfillment).await?;
        }
        if released == 0 {
            continue;
        }
        bump_allocated(tx, level, -released).await?;
        crate::ledger::fulfillment(tx, level, "released", released, order, fulfillment).await?;
        let left = allocated - released;
        if left == 0 {
            exec(
                tx,
                "DELETE FROM stock_reservations WHERE store_id = $1 AND order_id = $2 AND stock_level_id = $3",
                args![order, level],
            )
            .await?;
        } else {
            exec(
                tx,
                "UPDATE stock_reservations SET quantity = $4, updated_at = now() \
                 WHERE store_id = $1 AND order_id = $2 AND stock_level_id = $3",
                args![order, level, left],
            )
            .await?;
        }
    }
    Ok(())
}

/// Put returned units back on hand. Untracked variants are skipped.
pub(crate) async fn restock(
    tx: &mut Tx,
    order: Uuid,
    items: &[StockLine],
    reason: &str,
) -> Result<(), WorkflowError> {
    let items = tracked(tx, items).await?;
    let mut wanted: BTreeMap<(Uuid, Uuid), i32> = BTreeMap::new();
    for item in &items {
        if item.quantity <= 0 {
            return Err(WorkflowError::new("validation_error", "quantity is invalid"));
        }
        let location = match item.location_id {
            Some(location) => location,
            None => ensure_default_location(tx).await?,
        };
        let total = wanted.entry((item.variant_id, location)).or_default();
        *total = total.checked_add(item.quantity).ok_or_else(|| {
            WorkflowError::new("quantity_overflow", "stock quantity is too large")
        })?;
    }
    let pairs: Vec<(Uuid, Uuid)> = wanted.keys().copied().collect();
    let locked = crate::lock_or_create(tx, &pairs).await?;
    let mut levels: Vec<(Uuid, Uuid, i32)> = wanted
        .into_iter()
        .map(|((variant, location), quantity)| (variant, locked[&(variant, location)], quantity))
        .collect();
    levels.sort_by_key(|&(variant, level, _)| (variant, level));
    for (_, level, quantity) in levels {
        exec(
            tx,
            "UPDATE stock_levels SET count_on_hand = count_on_hand + $3, updated_at = now() \
             WHERE store_id = $1 AND id = $2",
            args![level, quantity],
        )
        .await?;
        crate::ledger::record(tx, level, "received", quantity, Some(reason), Some(order)).await?;
    }
    Ok(())
}
