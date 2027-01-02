//! Cart line edits.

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
    guard_edit(tx, &*ports.fulfillment, &*ports.pricing, &*ports.payment, cart_id).await?;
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
    let others: i32 = lines
        .iter()
        .filter(|other| other.variant_id == variant_id && other.id != item_id)
        .map(|other| other.quantity)
        .sum();
    let wanted = others + quantity;
    if raising {
        crate::orderable(
            tx,
            ports,
            cart.channel_id,
            &cart.currency,
            variant_id,
            wanted.max(1),
            cart.customer_id,
            crate::price_company(tx, ports, cart.customer_id, cart.company_id).await?,
        )
        .await?;
        if crate::stock_short(tx, cart_id, variant_id, wanted, true).await? {
            return Err(WorkflowError::new("out_of_stock", "variant is out of stock"));
        }
    }
    if quantity > 0 {
        ports
            .pricing
            .quantity_allowed(
                tx,
                &crate::price_request(
                    variant_id,
                    &cart.currency,
                    wanted.max(1),
                    cart.customer_id,
                    crate::price_company(tx, ports, cart.customer_id, cart.company_id).await?,
                ),
                variant_id,
                wanted.max(1),
            )
            .await?;
    }
    lines[line].quantity = quantity;
    lines.retain(|line| line.quantity > 0);
    if in_checkout(&cart) {
        let held = ports.fulfillment.stock_lines(tx, cart_id).await?;
        let items: Vec<StockLine> = lines
            .iter()
            .filter_map(|line| {
                let stock = held.iter().find(|s| s.variant_id == line.variant_id)?;
                Some(StockLine {
                    variant_id: line.variant_id,
                    quantity: line.quantity,
                    location_id: stock.location_id,
                })
            })
            .collect();
        // One ordered pass drops a removed line's hold while the line row still exists.
        if raising && !crate::awaits_pickup(tx, cart_id, &items).await? {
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
    if quantity > 0 {
        // Lowering an archived line must still succeed; only a raise requires the variant to stay orderable.
        match crate::orderable(
            tx,
            ports,
            cart.channel_id,
            &cart.currency,
            variant_id,
            wanted.max(1),
            cart.customer_id,
            crate::price_company(tx, ports, cart.customer_id, cart.company_id).await?,
        )
        .await
        {
            Ok((_, price)) => crate::set_line_price(tx, cart_id, variant_id, &price).await?,
            Err(err) if raising => return Err(err),
            Err(_) => {}
        }
    }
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
