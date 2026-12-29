//! Append-only stock movements, written in the transaction that changes the counter.

use ecom_kernel::Tx;
use ecom_kernel::ports::dto::WorkflowError;
use uuid::Uuid;

use crate::sql::{args, exec};

pub(crate) async fn record(
    tx: &Tx,
    level_id: Uuid,
    kind: &str,
    quantity: i32,
    reason: Option<&str>,
    order_id: Option<Uuid>,
) -> Result<(), WorkflowError> {
    if quantity == 0 {
        return Ok(());
    }
    let actor = tx.ctx().actor();
    let (actor_type, actor_id) = match actor.split_once(':') {
        Some((kind, id)) => (kind, Uuid::parse_str(id).ok()),
        None => (actor, None),
    };
    exec(
        tx,
        "INSERT INTO stock_movements (id, store_id, stock_level_id, kind, quantity, reason, order_id, \
         actor_type, actor_id, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, $6, $7, $8, $9, now(), now())",
        args![
            Uuid::now_v7(),
            level_id,
            kind,
            quantity,
            reason.map(str::to_string),
            order_id,
            actor_type,
            actor_id
        ],
    )
    .await?;
    Ok(())
}

pub(crate) async fn reserved(
    tx: &Tx,
    level_id: Uuid,
    delta: i32,
    reason: &str,
    order_id: Option<Uuid>,
) -> Result<(), WorkflowError> {
    let kind = if delta > 0 { "reserved" } else { "unreserved" };
    record(tx, level_id, kind, delta.abs(), Some(reason), order_id).await
}

/// Move on-hand stock of a locked level by `delta` and record the adjustment.
pub(crate) async fn adjust(
    tx: &Tx,
    level_id: Uuid,
    current: i32,
    delta: i32,
    reason: &str,
) -> Result<(), WorkflowError> {
    if delta == 0 {
        return Ok(());
    }
    let next = current
        .checked_add(delta)
        .ok_or_else(|| WorkflowError::new("quantity_overflow", "stock quantity is too large"))?;
    if delta < 0 && next < 0 {
        return Err(WorkflowError::new(
            "negative_stock",
            "on-hand stock cannot go below zero",
        ));
    }
    exec(
        tx,
        "UPDATE stock_levels SET count_on_hand = $3, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![level_id, next],
    )
    .await?;
    record(tx, level_id, "adjusted", delta, Some(reason), None).await
}
