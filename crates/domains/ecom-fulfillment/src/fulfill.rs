//! Order fulfillment records and the shipments staff make from them.

use ecom_kernel::Tx;
use ecom_kernel::ports::Ports;
use ecom_kernel::ports::dto::{FulfillmentSummary, WorkflowError};
use ecom_types::{CurrencyCode, Money};
use rust_decimal::Decimal;
use sea_orm::QueryResult;
use uuid::Uuid;

use crate::config;
use crate::sql::{self, Result, all, exec, one};

#[derive(Clone, Debug, PartialEq)]
pub struct OrderFulfillment {
    pub id: Uuid,
    pub number: String,
    pub order_id: Uuid,
    pub status: String,
    pub fulfillment_type: String,
    pub stock_location_id: Uuid,
    pub currency: String,
    pub cost: String,
    pub total: String,
    pub delivery_method_name: Option<String>,
    pub items: Vec<FulfillmentItem>,
    pub deliveries: Vec<Delivery>,
    pub fulfilled_at: Option<String>,
    pub delivered_at: Option<String>,
    pub canceled_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FulfillmentItem {
    pub id: Uuid,
    pub line_item_id: Uuid,
    pub variant_id: Uuid,
    pub name: String,
    pub quantity: i32,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Delivery {
    pub id: Uuid,
    pub tracking_number: String,
    pub carrier: Option<String>,
    pub status: String,
    pub delivered_at: Option<String>,
}

fn missing_order() -> WorkflowError {
    WorkflowError::new("not_found", "order was not found")
}

fn stamp(tx: &Tx, col: &str) -> String {
    format!(
        "{} AS {col}",
        ecom_db::dialect::rfc3339_expr(tx.dialect(), col)
    )
}

fn priced(amount: Decimal, currency: CurrencyCode) -> String {
    sql::money_amount(Money { amount, currency })
}

/// The location holding the order's allocation, or the default location allocation uses.
async fn allocating_location(tx: &Tx, order: Uuid) -> Result<Option<Uuid>> {
    let held = one(
        tx,
        "SELECT l.stock_location_id AS id FROM stock_reservations r \
         JOIN stock_levels l ON l.store_id = r.store_id AND l.id = r.stock_level_id \
         WHERE r.store_id = $1 AND r.order_id = $2 ORDER BY l.stock_location_id LIMIT 1",
        vec![order.into()],
    )
    .await?;
    let row = match held {
        Some(row) => Some(row),
        None => {
            one(
                tx,
                "SELECT id FROM stock_locations WHERE store_id = $1 AND seller_id IS NULL \
                 AND deleted_at IS NULL ORDER BY is_default DESC, active DESC, id LIMIT 1",
                vec![],
            )
            .await?
        }
    };
    row.map(|row| sql::id(&row, "id")).transpose()
}

async fn has_fulfillments(tx: &Tx, order: Uuid) -> Result<bool> {
    Ok(one(
        tx,
        "SELECT id FROM fulfillments WHERE store_id = $1 AND order_id = $2 LIMIT 1",
        vec![order.into()],
    )
    .await?
    .is_some())
}

/// Create the order's first fulfillment from its lines and chosen rate, unless it has one.
async fn ensure(tx: &Tx, order: Uuid, finalized: bool) -> Result<()> {
    if has_fulfillments(tx, order).await? {
        return Ok(());
    }
    let lines = all(
        tx,
        "SELECT id, variant_id, quantity FROM line_items \
         WHERE store_id = $1 AND order_id = $2 AND quantity > 0 ORDER BY id",
        vec![order.into()],
    )
    .await?;
    let Some(location) = allocating_location(tx, order).await? else {
        return Ok(());
    };
    if lines.is_empty() {
        return Ok(());
    }
    let row = one(
        tx,
        "SELECT number, currency, ship_address_id, delivery_total FROM orders \
         WHERE store_id = $1 AND id = $2",
        vec![order.into()],
    )
    .await?
    .ok_or_else(missing_order)?;
    let rate = one(
        tx,
        "SELECT fulfillment_id, delivery_profile_id FROM delivery_rates \
         WHERE store_id = $1 AND order_id = $2 ORDER BY selected DESC, id LIMIT 1",
        vec![order.into()],
    )
    .await?;
    let (id, profile) = match rate {
        Some(rate) => (
            sql::id(&rate, "fulfillment_id")?,
            sql::opt_id(&rate, "delivery_profile_id")?,
        ),
        None => (Uuid::now_v7(), config::shipping_profile(tx).await?),
    };
    let cost = sql::money(tx, &row, "delivery_total")?;
    exec(
        tx,
        "INSERT INTO fulfillments (id, store_id, order_id, sequence, number, stock_location_id, \
         address_id, delivery_profile_id, currency, cost, pre_tax_amount, created_at, updated_at) \
         VALUES ($2, $1, $3, 1, $4, $5, $6, $7, $8, $9, $9, now(), now())",
        vec![
            id.into(),
            order.into(),
            format!("{}-F1", sql::text(&row, "number")?).into(),
            location.into(),
            sql::opt_id(&row, "ship_address_id")?.into(),
            profile.into(),
            sql::text(&row, "currency")?.into(),
            cost.into(),
        ],
    )
    .await?;
    for line in &lines {
        exec(
            tx,
            "INSERT INTO fulfillment_items (id, store_id, fulfillment_id, line_item_id, variant_id, \
             order_id, quantity, finalized, created_at, updated_at) \
             VALUES ($2, $1, $3, $4, $5, $6, $7, $8, now(), now())",
            vec![
                Uuid::now_v7().into(),
                id.into(),
                sql::id(line, "id")?.into(),
                sql::id(line, "variant_id")?.into(),
                order.into(),
                sql::int(line, "quantity")?.into(),
                finalized.into(),
            ],
        )
        .await?;
    }
    Ok(())
}

pub(crate) async fn transfer_owner(tx: &mut Tx, cart: Uuid, order: Uuid) -> Result<()> {
    exec(
        tx,
        "UPDATE delivery_rates SET order_id = $3, cart_id = NULL, updated_at = now() \
         WHERE store_id = $1 AND cart_id = $2",
        vec![cart.into(), order.into()],
    )
    .await?;
    ensure(tx, order, false).await
}

pub(crate) async fn return_to_cart(tx: &mut Tx, order: Uuid, cart: Uuid) -> Result<()> {
    exec(
        tx,
        "UPDATE delivery_rates SET cart_id = $3, order_id = NULL, updated_at = now() \
         WHERE store_id = $1 AND order_id = $2",
        vec![order.into(), cart.into()],
    )
    .await?;
    // Cart fulfillments live on their rates, which keep the fulfillment id.
    for statement in [
        "DELETE FROM deliveries WHERE store_id = $1 AND fulfillment_id IN \
         (SELECT id FROM fulfillments WHERE store_id = $1 AND order_id = $2)",
        "DELETE FROM fulfillment_items WHERE store_id = $1 AND order_id = $2",
        "DELETE FROM fulfillments WHERE store_id = $1 AND order_id = $2",
    ] {
        exec(tx, statement, vec![order.into()]).await?;
    }
    Ok(())
}

/// Finish the order's fulfillment once its stock is allocated. Running it again changes nothing.
pub(crate) async fn finalize(tx: &mut Tx, order: Uuid) -> Result<()> {
    let row = one(
        tx,
        "SELECT cart_id FROM orders WHERE store_id = $1 AND id = $2",
        vec![order.into()],
    )
    .await?
    .ok_or_else(missing_order)?;
    match sql::opt_id(&row, "cart_id")? {
        Some(cart) => transfer_owner(tx, cart, order).await?,
        None => ensure(tx, order, true).await?,
    }
    // The default location may have changed while the payment ran.
    if let Some(location) = allocating_location(tx, order).await? {
        exec(
            tx,
            "UPDATE fulfillments SET stock_location_id = $3, updated_at = now() \
             WHERE store_id = $1 AND order_id = $2 AND status = 'unfulfilled' AND stock_location_id <> $3",
            vec![order.into(), location.into()],
        )
        .await?;
    }
    exec(
        tx,
        "UPDATE fulfillment_items SET finalized = $3, updated_at = now() \
         WHERE store_id = $1 AND order_id = $2",
        vec![order.into(), true.into()],
    )
    .await?;
    Ok(())
}

pub(crate) async fn status_summary(tx: &Tx, order: Uuid) -> Result<FulfillmentSummary> {
    let statuses = all(
        tx,
        "SELECT status FROM fulfillments WHERE store_id = $1 AND order_id = $2 ORDER BY sequence",
        vec![order.into()],
    )
    .await?
    .iter()
    .map(|row| sql::text(row, "status"))
    .collect::<Result<Vec<_>>>()?;
    let backordered = one(
        tx,
        "SELECT i.id FROM fulfillment_items i JOIN fulfillments f \
         ON f.store_id = i.store_id AND f.id = i.fulfillment_id \
         WHERE i.store_id = $1 AND i.order_id = $2 AND i.status = 'backordered' \
         AND f.status <> 'canceled' LIMIT 1",
        vec![order.into()],
    )
    .await?
    .is_some();
    Ok(FulfillmentSummary {
        statuses,
        backordered,
    })
}

fn header(tx: &Tx, row: &QueryResult) -> Result<OrderFulfillment> {
    let currency = CurrencyCode::parse(&sql::text(row, "currency")?).map_err(sql::db_err)?;
    let cost = sql::money(tx, row, "cost")?;
    let total = cost
        + sql::money(tx, row, "discount_total")?
        + sql::money(tx, row, "fee_total")?
        + sql::money(tx, row, "additional_tax_total")?;
    Ok(OrderFulfillment {
        id: sql::id(row, "id")?,
        number: sql::text(row, "number")?,
        order_id: sql::id(row, "order_id")?,
        status: sql::text(row, "status")?,
        fulfillment_type: sql::text(row, "fulfillment_type")?,
        stock_location_id: sql::id(row, "stock_location_id")?,
        currency: currency.to_string(),
        cost: priced(cost, currency),
        total: priced(total, currency),
        delivery_method_name: sql::opt_text(row, "delivery_method_name")?,
        items: Vec::new(),
        deliveries: Vec::new(),
        fulfilled_at: sql::opt_text(row, "fulfilled_at")?,
        delivered_at: sql::opt_text(row, "delivered_at")?,
        canceled_at: sql::opt_text(row, "canceled_at")?,
    })
}

/// The fulfillments stored for an order, in sequence.
pub async fn order_fulfillments(tx: &Tx, order: Uuid) -> Result<Vec<OrderFulfillment>> {
    let select = format!(
        "SELECT f.id, f.number, f.order_id, f.status, f.fulfillment_type, f.stock_location_id, \
         f.currency, f.cost, f.discount_total, f.fee_total, f.additional_tax_total, \
         (SELECT r.name FROM delivery_rates r WHERE r.store_id = f.store_id \
           AND r.fulfillment_id = f.id AND r.selected) AS delivery_method_name, \
         {}, {}, {} FROM fulfillments f WHERE f.store_id = $1 AND f.order_id = $2 ORDER BY f.sequence",
        stamp(tx, "fulfilled_at"),
        stamp(tx, "delivered_at"),
        stamp(tx, "canceled_at"),
    );
    let mut out = all(tx, &select, vec![order.into()])
        .await?
        .iter()
        .map(|row| header(tx, row))
        .collect::<Result<Vec<_>>>()?;
    if out.is_empty() {
        return Ok(out);
    }
    let items = all(
        tx,
        "SELECT i.id, i.fulfillment_id, i.line_item_id, i.variant_id, i.quantity, i.status, \
         COALESCE(l.name, '') AS name FROM fulfillment_items i \
         LEFT JOIN line_items l ON l.store_id = i.store_id AND l.id = i.line_item_id \
         WHERE i.store_id = $1 AND i.order_id = $2 ORDER BY i.line_item_id, i.id",
        vec![order.into()],
    )
    .await?;
    for row in &items {
        let owner = sql::id(row, "fulfillment_id")?;
        if let Some(f) = out.iter_mut().find(|f| f.id == owner) {
            f.items.push(FulfillmentItem {
                id: sql::id(row, "id")?,
                line_item_id: sql::id(row, "line_item_id")?,
                variant_id: sql::id(row, "variant_id")?,
                name: sql::text(row, "name")?,
                quantity: sql::int(row, "quantity")?,
                status: sql::text(row, "status")?,
            });
        }
    }
    let select = format!(
        "SELECT d.id, d.fulfillment_id, d.tracking_number, d.carrier, d.status, {} FROM deliveries d \
         JOIN fulfillments f ON f.store_id = d.store_id AND f.id = d.fulfillment_id \
         WHERE d.store_id = $1 AND f.order_id = $2 ORDER BY d.created_at, d.id",
        format_args!(
            "{} AS delivered_at",
            ecom_db::dialect::rfc3339_expr(tx.dialect(), "d.delivered_at")
        ),
    );
    for row in &all(tx, &select, vec![order.into()]).await? {
        let owner = sql::id(row, "fulfillment_id")?;
        if let Some(f) = out.iter_mut().find(|f| f.id == owner) {
            f.deliveries.push(Delivery {
                id: sql::id(row, "id")?,
                tracking_number: sql::text(row, "tracking_number")?,
                carrier: sql::opt_text(row, "carrier")?,
                status: sql::text(row, "status")?,
                delivered_at: sql::opt_text(row, "delivered_at")?,
            });
        }
    }
    Ok(out)
}

/// List an order's fulfillments, giving a placed order that predates them its first one.
pub async fn list_fulfillments(
    tx: &mut Tx,
    ports: &Ports,
    order: Uuid,
) -> Result<Vec<OrderFulfillment>> {
    if !has_fulfillments(tx, order).await? {
        let state = ports.order.lock(tx, order).await?;
        if state.status == "placed" {
            ensure(tx, order, true).await?;
            ports.order.refresh_status(tx, ports, order).await?;
        }
    }
    order_fulfillments(tx, order).await
}
