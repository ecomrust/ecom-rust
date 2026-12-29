//! Cart line edits and the delivery methods a shopper can choose.

use ecom_kernel::Tx;
use ecom_kernel::ports::Ports;
use ecom_kernel::ports::dto::{StockLine, WorkflowError};
use sea_orm::ConnectionTrait;
use uuid::Uuid;

use crate::sql::query;
use crate::{CartBody, db_err, guard_edit, in_checkout, load_access, load_body, load_lines};

pub async fn update_item(
    tx: &mut Tx,
    ports: &Ports,
    cart_id: Uuid,
    item_id: Uuid,
    quantity: i32,
) -> Result<CartBody, WorkflowError> {
    if !(0..=1_000_000).contains(&quantity) {
        return Err(WorkflowError::new("validation_error", "quantity is invalid"));
    }
    guard_edit(tx, cart_id).await?;
    let cart = load_access(tx, cart_id)
        .await?
        .ok_or_else(|| WorkflowError::new("not_found", "cart was not found"))?;
    let mut lines = load_lines(tx, cart_id).await?;
    let line = lines
        .iter()
        .position(|line| line.id == item_id)
        .ok_or_else(|| WorkflowError::new("not_found", "cart line was not found"))?;
    let variant_id = lines[line].variant_id;
    let current = lines[line].quantity;
    let raising = quantity > current;
    if raising {
        crate::orderable(tx, ports, cart.channel_id, &cart.currency, variant_id).await?;
        let others: i32 = lines
            .iter()
            .filter(|other| other.variant_id == variant_id && other.id != item_id)
            .map(|other| other.quantity)
            .sum();
        if crate::stock_short(tx, cart_id, variant_id, others + quantity).await? {
            return Err(WorkflowError::new("out_of_stock", "variant is out of stock"));
        }
    }
    lines[line].quantity = quantity;
    lines.retain(|line| line.quantity > 0);
    if in_checkout(&cart) {
        let items: Vec<StockLine> = lines
            .iter()
            .map(|line| StockLine {
                variant_id: line.variant_id,
                quantity: line.quantity,
                location_id: None,
            })
            .collect();
        // One ordered pass drops a removed line's hold while the line row still exists.
        if raising {
            ports.inventory.reserve(tx, cart_id, &items).await?;
        } else {
            ports.inventory.reserve_available(tx, cart_id, &items).await?;
        }
    }
    let write = if quantity == 0 {
        query(
            tx,
            "DELETE FROM line_items WHERE store_id = $1 AND cart_id = $2 AND id = $3",
            vec![cart_id.into(), item_id.into()],
        )
    } else {
        query(
            tx,
            "UPDATE line_items SET quantity = $4, updated_at = now() \
             WHERE store_id = $1 AND cart_id = $2 AND id = $3",
            vec![cart_id.into(), item_id.into(), quantity.into()],
        )
    };
    tx.conn().execute_raw(write).await.map_err(db_err)?;
    crate::recalculate(tx, cart_id).await?;
    load_body(tx, ports, cart_id, false).await
}

pub async fn remove_item(
    tx: &mut Tx,
    ports: &Ports,
    cart_id: Uuid,
    item_id: Uuid,
) -> Result<CartBody, WorkflowError> {
    update_item(tx, ports, cart_id, item_id, 0).await
}

#[derive(Clone, Debug)]
pub struct DeliveryMethod {
    pub id: Uuid,
    pub name: String,
    pub code: Option<String>,
    pub is_default: bool,
}

pub async fn delivery_methods(tx: &Tx) -> Result<Vec<DeliveryMethod>, WorkflowError> {
    // `AND col` and `col DESC` read the same on PostgreSQL booleans and SQLite integers.
    let sql = "SELECT id, name, code, is_default FROM delivery_methods \
               WHERE store_id = $1 AND active AND storefront_visible AND deleted_at IS NULL \
               ORDER BY is_default DESC, name, id";
    let rows = tx.conn().query_all_raw(query(tx, sql, Vec::new())).await.map_err(db_err)?;
    rows.iter()
        .map(|row| {
            Ok(DeliveryMethod {
                id: crate::parse_uuid(tx.dialect(), row, "id").map_err(crate::parse_err)?,
                name: row.try_get("", "name").map_err(db_err)?,
                code: crate::text(row, "code")?,
                is_default: crate::sql::flag(row, "is_default").map_err(crate::parse_err)?,
            })
        })
        .collect()
}
