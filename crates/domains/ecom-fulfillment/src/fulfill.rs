//! Order fulfillment records and the shipments staff make from them.

use std::collections::BTreeMap;

use ecom_db::Dialect;
use ecom_kernel::Tx;
use ecom_kernel::ports::Ports;
use ecom_kernel::ports::dto::{FulfillmentSummary, OrderState, StockLine, WorkflowError};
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
        "SELECT l.id, l.source_line_item_id, l.variant_id, l.quantity, COALESCE(d.kind, 'shipping') AS kind FROM line_items l \
         LEFT JOIN products p ON p.store_id = l.store_id AND p.id = l.product_id \
         LEFT JOIN delivery_profiles d ON d.store_id = p.store_id AND d.id = p.delivery_profile_id \
         WHERE l.store_id = $1 AND l.order_id = $2 AND l.quantity > 0 ORDER BY l.id",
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
        "SELECT number, currency, ship_address_id, delivery_total, preferred_stock_location_id FROM orders \
         WHERE store_id = $1 AND id = $2",
        vec![order.into()],
    )
    .await?
    .ok_or_else(missing_order)?;
    // A quoted order keeps the delivery it was priced with.
    let snapshot = crate::quoting::quoted_downloads(tx, order).await?;
    let (mut physical, mut downloads) = (Vec::new(), Vec::new());
    for line in &lines {
        let digital = match (&snapshot, sql::opt_id(line, "source_line_item_id")?) {
            (Some(quoted), Some(source)) => quoted.contains(&source),
            _ => sql::text(line, "kind")? == "digital",
        };
        if digital {
            downloads.push(line)
        } else {
            physical.push(line)
        }
    }
    let mut sequence = 0;
    for (kind, lines) in [("shipping", physical), ("digital", downloads)] {
        if lines.is_empty() {
            continue;
        }
        sequence += 1;
        let digital = kind == "digital";
        let pickup = sql::opt_id(&row, "preferred_stock_location_id")?.filter(|_| !digital);
        let kind = if pickup.is_some() { "pickup" } else { kind };
        let rate = one(
            tx,
            &format!(
                "SELECT fulfillment_id, delivery_profile_id FROM delivery_rates \
                 WHERE store_id = $1 AND order_id = $2 AND fulfillment_type {} 'digital' \
                 ORDER BY selected DESC, id LIMIT 1",
                if digital { "=" } else { "<>" }
            ),
            vec![order.into()],
        )
        .await?;
        let (id, profile) = match rate {
            Some(rate) => (
                sql::id(&rate, "fulfillment_id")?,
                sql::opt_id(&rate, "delivery_profile_id")?,
            ),
            None if digital => (Uuid::now_v7(), config::digital_profile(tx).await?),
            None => (Uuid::now_v7(), config::shipping_profile(tx).await?),
        };
        let cost = if sequence == 1 { sql::money(tx, &row, "delivery_total")? } else { Decimal::ZERO };
        let address = if kind == "shipping" { sql::opt_id(&row, "ship_address_id")? } else { None };
        exec(
            tx,
            "INSERT INTO fulfillments (id, store_id, order_id, sequence, number, stock_location_id, \
             address_id, delivery_profile_id, currency, cost, pre_tax_amount, fulfillment_type, created_at, updated_at) \
             VALUES ($2, $1, $3, $10, $4, $5, $6, $7, $8, $9, $9, $11, now(), now())",
            vec![
                id.into(),
                order.into(),
                format!("{}-F{sequence}", sql::text(&row, "number")?).into(),
                pickup.unwrap_or(location).into(),
                address.into(),
                profile.into(),
                sql::text(&row, "currency")?.into(),
                cost.into(),
                sequence.into(),
                kind.into(),
            ],
        )
        .await?;
        add_items(tx, order, id, &lines, finalized).await?;
    }
    Ok(())
}

async fn add_items(tx: &Tx, order: Uuid, id: Uuid, lines: &[&QueryResult], finalized: bool) -> Result<()> {
    for line in lines {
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
             WHERE store_id = $1 AND order_id = $2 AND status = 'unfulfilled' AND fulfillment_type <> 'pickup' \
             AND stock_location_id <> $3",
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

pub(crate) async fn write_totals(tx: &Tx, order: Uuid, fulfillment: Uuid, t: &ecom_kernel::ports::dto::TargetTotals) -> Result<()> {
    let parse = |raw: &str| raw.parse::<Decimal>().map_err(sql::db_err);
    // Fulfillments store discounts as a negative amount.
    exec(
        tx,
        "UPDATE fulfillments SET discount_total = $4, fee_total = $5, included_tax_total = $6, \
         additional_tax_total = $7, pre_tax_amount = $8, updated_at = now() \
         WHERE store_id = $1 AND order_id = $2 AND id = $3",
        vec![
            order.into(),
            fulfillment.into(),
            (-parse(&t.discount_total)?).into(),
            parse(&t.fee_total)?.into(),
            parse(&t.included_tax_total)?.into(),
            parse(&t.additional_tax_total)?.into(),
            parse(&t.pre_tax_amount)?.into(),
        ],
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
    let state = ports.order.lock(tx, order).await?;
    if state.status == "placed" && !has_fulfillments(tx, order).await? {
        ensure(tx, order, true).await?;
        ports.order.refresh_status(tx, ports, order).await?;
    }
    order_fulfillments(tx, order).await
}

#[derive(Clone, Debug, Default)]
pub struct FulfillInput {
    /// Units per line item. `None` ships every unit.
    pub items: Option<Vec<(Uuid, i32)>>,
    pub tracking_number: Option<String>,
    pub carrier: Option<String>,
    /// Whether the customer is emailed about the shipment. `None` means yes.
    pub notify_customer: Option<bool>,
}

#[derive(Clone, Debug, Default)]
pub struct TrackingInput {
    pub tracking_number: Option<String>,
    /// `Some(None)` clears the carrier.
    pub carrier: Option<Option<String>>,
}

fn missing() -> WorkflowError {
    WorkflowError::new("not_found", "fulfillment was not found")
}

fn refused(code: &'static str, message: &str) -> WorkflowError {
    WorkflowError::new(code, message)
}

fn normalized(field: &'static str, raw: &str) -> Result<Option<String>> {
    let value = raw.trim();
    if value.chars().count() > 255 || value.chars().any(char::is_control) {
        return Err(WorkflowError::invalid(field, "is invalid"));
    }
    Ok((!value.is_empty()).then(|| value.to_string()))
}

fn tracking(raw: &str) -> Result<Option<String>> {
    let Some(value) = normalized("tracking_number", raw)? else {
        return Ok(None);
    };
    normalized("tracking_number", &value.to_uppercase())
}

async fn load(tx: &Tx, order: Uuid, id: Uuid) -> Result<OrderFulfillment> {
    order_fulfillments(tx, order)
        .await?
        .into_iter()
        .find(|f| f.id == id)
        .ok_or_else(missing)
}

/// Lock the order and then its fulfillment.
async fn lock(
    tx: &mut Tx,
    ports: &Ports,
    order: Uuid,
    id: Uuid,
) -> Result<(OrderState, OrderFulfillment)> {
    let state = ports.order.lock(tx, order).await?;
    let lock = match tx.dialect() {
        Dialect::Postgres => " FOR UPDATE",
        Dialect::Sqlite => "",
    };
    let row = one(
        tx,
        &format!(
            "SELECT dispatch_claimed_at IS NOT NULL AS claimed FROM fulfillments \
             WHERE store_id = $1 AND order_id = $2 AND id = $3{lock}"
        ),
        vec![order.into(), id.into()],
    )
    .await?
    .ok_or_else(missing)?;
    if sql::flag(&row, "claimed")? {
        return Err(refused(
            "dispatch_in_progress",
            "fulfillment is being dispatched",
        ));
    }
    Ok((state, load(tx, order, id).await?))
}

async fn set_status(tx: &Tx, id: Uuid, status: &str, at: &str) -> Result<()> {
    exec(
        tx,
        &format!(
            "UPDATE fulfillments SET status = $3, {at} = now(), lock_version = lock_version + 1, \
             updated_at = now() WHERE store_id = $1 AND id = $2"
        ),
        vec![id.into(), status.into()],
    )
    .await?;
    Ok(())
}

fn stock(f: &OrderFulfillment) -> Vec<StockLine> {
    f.items
        .iter()
        .map(|item| StockLine {
            variant_id: item.variant_id,
            quantity: item.quantity,
            location_id: Some(f.stock_location_id),
        })
        .collect()
}

/// Units to ship per item, in the fulfillment's item order.
fn requested(f: &OrderFulfillment, items: Option<&[(Uuid, i32)]>) -> Result<Vec<i32>> {
    let Some(items) = items else {
        return Ok(f.items.iter().map(|item| item.quantity).collect());
    };
    let mut wanted: BTreeMap<Uuid, i32> = BTreeMap::new();
    for &(line, quantity) in items {
        if quantity < 0 {
            return Err(WorkflowError::invalid(
                "items",
                "quantity cannot be negative",
            ));
        }
        if !f.items.iter().any(|item| item.line_item_id == line) {
            return Err(refused(
                "not_in_fulfillment",
                "item is not in this fulfillment",
            ));
        }
        if wanted.insert(line, quantity).is_some() {
            return Err(WorkflowError::invalid("items", "lists a line item twice"));
        }
    }
    let mut out = Vec::with_capacity(f.items.len());
    for item in &f.items {
        let left = wanted.entry(item.line_item_id).or_default();
        let take = (*left).min(item.quantity);
        *left -= take;
        out.push(take);
    }
    if wanted.values().any(|left| *left > 0) {
        return Err(refused(
            "insufficient_quantity",
            "more units than the fulfillment holds",
        ));
    }
    if out.iter().all(|take| *take == 0) {
        return Err(WorkflowError::invalid("items", "needs at least one unit"));
    }
    Ok(out)
}

/// Move the units left behind into a new unfulfilled fulfillment.
async fn split_off(tx: &Tx, state: &OrderState, f: &OrderFulfillment, ship: &[i32]) -> Result<()> {
    let row = one(
        tx,
        "SELECT MAX(sequence) AS last FROM fulfillments WHERE store_id = $1 AND order_id = $2",
        vec![f.order_id.into()],
    )
    .await?
    .ok_or_else(missing)?;
    let sequence = sql::int(&row, "last")? + 1;
    let rest = Uuid::now_v7();
    exec(
        tx,
        "INSERT INTO fulfillments (id, store_id, order_id, sequence, number, stock_location_id, \
         address_id, delivery_profile_id, fulfillment_type, currency, created_at, updated_at) \
         SELECT $3, store_id, order_id, $4, $5, stock_location_id, address_id, delivery_profile_id, \
         fulfillment_type, currency, now(), now() FROM fulfillments WHERE store_id = $1 AND id = $2",
        vec![
            f.id.into(),
            rest.into(),
            sequence.into(),
            format!("{}-F{sequence}", state.number).into(),
        ],
    )
    .await?;
    let mut meta = metadata(tx, f.id).await?;
    meta[SPLIT] = true.into();
    exec(
        tx,
        "UPDATE fulfillments SET metadata = $3 WHERE store_id = $1 AND id = $2",
        vec![f.id.into(), (&meta).into()],
    )
    .await?;
    for (item, &take) in f.items.iter().zip(ship) {
        let left = item.quantity - take;
        if left == 0 {
            continue;
        }
        if take == 0 {
            exec(
                tx,
                "UPDATE fulfillment_items SET fulfillment_id = $3, updated_at = now() \
                 WHERE store_id = $1 AND id = $2",
                vec![item.id.into(), rest.into()],
            )
            .await?;
            continue;
        }
        exec(
            tx,
            "UPDATE fulfillment_items SET quantity = $3, updated_at = now() WHERE store_id = $1 AND id = $2",
            vec![item.id.into(), take.into()],
        )
        .await?;
        exec(
            tx,
            "INSERT INTO fulfillment_items (id, store_id, fulfillment_id, line_item_id, variant_id, \
             order_id, quantity, status, finalized, created_at, updated_at) \
             VALUES ($2, $1, $3, $4, $5, $6, $7, $8, $9, now(), now())",
            vec![
                Uuid::now_v7().into(),
                rest.into(),
                item.line_item_id.into(),
                item.variant_id.into(),
                f.order_id.into(),
                left.into(),
                item.status.as_str().into(),
                true.into(),
            ],
        )
        .await?;
    }
    Ok(())
}

async fn upsert_delivery(
    tx: &Tx,
    f: &OrderFulfillment,
    number: Option<String>,
    carrier: Option<Option<String>>,
) -> Result<()> {
    match f.deliveries.first() {
        Some(current) => {
            exec(
                tx,
                "UPDATE deliveries SET tracking_number = $3, carrier = $4, updated_at = now() \
                 WHERE store_id = $1 AND id = $2",
                vec![
                    current.id.into(),
                    number
                        .unwrap_or_else(|| current.tracking_number.clone())
                        .into(),
                    carrier.unwrap_or_else(|| current.carrier.clone()).into(),
                ],
            )
            .await?;
        }
        None => {
            let number =
                number.ok_or_else(|| WorkflowError::invalid("tracking_number", "is required"))?;
            exec(
                tx,
                "INSERT INTO deliveries (id, store_id, fulfillment_id, tracking_number, carrier, \
                 created_at, updated_at) VALUES ($2, $1, $3, $4, $5, now(), now())",
                vec![
                    Uuid::now_v7().into(),
                    f.id.into(),
                    number.into(),
                    carrier.flatten().into(),
                ],
            )
            .await?;
        }
    }
    Ok(())
}

async fn metadata(tx: &Tx, id: Uuid) -> Result<serde_json::Value> {
    let row = one(
        tx,
        "SELECT metadata::text AS metadata FROM fulfillments WHERE store_id = $1 AND id = $2",
        vec![id.into()],
    )
    .await?
    .ok_or_else(missing)?;
    sql::json(&row, "metadata")
}

/// Whether a repeated request describes the shipment `f` already made.
async fn repeats(
    tx: &Tx,
    f: &OrderFulfillment,
    items: Option<&[(Uuid, i32)]>,
    number: Option<&str>,
    carrier: Option<&str>,
) -> Result<bool> {
    let delivery = f.deliveries.first();
    // Tracking recorded before shipping stays when the request leaves it out.
    if (number.is_some() && delivery.map(|d| d.tracking_number.as_str()) != number)
        || (carrier.is_some() && delivery.and_then(|d| d.carrier.as_deref()) != carrier)
    {
        return Ok(false);
    }
    let Some(items) = items else {
        return Ok(metadata(tx, f.id).await?[SPLIT] != true);
    };
    // Lines sent as zero moved to the remainder.
    let items: Vec<_> = items.iter().copied().filter(|(_, q)| *q != 0).collect();
    Ok(requested(f, Some(&items)).is_ok_and(|ship| {
        f.items
            .iter()
            .zip(&ship)
            .all(|(item, take)| item.quantity == *take)
    }))
}

/// Metadata key set on a fulfillment that shipped only part of its units.
const SPLIT: &str = "partially_shipped";

/// Ship some or all of a fulfillment's units. The fulfillment keeps the shipped units and any
/// remainder moves to a new unfulfilled one. Repeating a finished shipment changes nothing.
pub async fn fulfill(
    tx: &mut Tx,
    ports: &Ports,
    order: Uuid,
    id: Uuid,
    input: FulfillInput,
) -> Result<OrderFulfillment> {
    let number = match &input.tracking_number {
        Some(raw) => tracking(raw)?,
        None => None,
    };
    let carrier = match &input.carrier {
        Some(raw) => normalized("carrier", raw)?,
        None => None,
    };
    let (state, mut f) = lock(tx, ports, order, id).await?;
    if state.status != "placed" {
        return Err(refused("order_not_placed", "order is not placed"));
    }
    match f.status.as_str() {
        "unfulfilled" => {}
        "fulfilled" | "delivered" => {
            let same = repeats(
                tx,
                &f,
                input.items.as_deref(),
                number.as_deref(),
                carrier.as_deref(),
            )
            .await?;
            return if same {
                Ok(f)
            } else {
                Err(refused(
                    "cannot_fulfill",
                    "fulfillment is already fulfilled",
                ))
            };
        }
        _ => return Err(refused("cannot_fulfill", "fulfillment cannot be fulfilled")),
    }
    let digital = f.fulfillment_type == "digital";
    // A gateway capture under way still holds the funds digital delivery waits for.
    if if digital { !state.funds_held } else { state.unpaid } {
        return Err(refused("order_not_paid", "order is not paid"));
    }
    let ship = requested(&f, input.items.as_deref())?;
    if f.items
        .iter()
        .zip(&ship)
        .any(|(item, take)| *take > 0 && item.status == "backordered")
    {
        return Err(refused("backordered_units", "some units are backordered"));
    }
    if f.items
        .iter()
        .zip(&ship)
        .any(|(item, take)| item.quantity != *take)
    {
        split_off(tx, &state, &f, &ship).await?;
        f = load(tx, order, id).await?;
    }
    // Digital units hold no stock, even if the product became physical since.
    if !digital {
        ports.inventory.ship(tx, order, id, &stock(&f)).await?;
    }
    if number.is_some() || carrier.is_some() {
        upsert_delivery(tx, &f, number, carrier.map(Some)).await?;
    }
    exec(
        tx,
        "UPDATE fulfillment_items SET status = 'shipped', updated_at = now() \
         WHERE store_id = $1 AND fulfillment_id = $2",
        vec![id.into()],
    )
    .await?;
    if digital {
        crate::digital::issue(tx, &f).await?;
    }
    set_status(tx, id, "fulfilled", "fulfilled_at").await?;
    ports.order.refresh_status(tx, ports, order).await?;
    let f = load(tx, order, id).await?;
    let payload = serde_json::json!({
        "fulfillment_id": f.id,
        "order_id": order,
        "number": f.number,
        "fulfillment_type": f.fulfillment_type,
        "notify_customer": input.notify_customer.unwrap_or(true),
    });
    tx.emit(ecom_kernel::ports::FULFILLMENT_FULFILLED, &payload.to_string())
        .await
        .map_err(sql::db_err)?;
    Ok(f)
}

pub(crate) async fn email_data(tx: &Tx, id: Uuid) -> Result<Option<ecom_kernel::ports::dto::FulfillmentEmail>> {
    let Some(row) = one(
        tx,
        "SELECT order_id FROM fulfillments WHERE store_id = $1 AND id = $2 AND order_id IS NOT NULL",
        vec![id.into()],
    )
    .await?
    else {
        return Ok(None);
    };
    let order = sql::id(&row, "order_id")?;
    let f = match load(tx, order, id).await {
        Err(err) if err.code == "not_found" => return Ok(None),
        found => found?,
    };
    let delivery = f.deliveries.into_iter().next();
    Ok(Some(ecom_kernel::ports::dto::FulfillmentEmail {
        order_id: order,
        number: f.number,
        fulfillment_type: f.fulfillment_type,
        carrier: delivery.as_ref().and_then(|d| d.carrier.clone()),
        tracking_number: delivery.map(|d| d.tracking_number),
        items: f.items.into_iter().map(|i| (i.name, i.quantity)).collect(),
    }))
}

pub async fn update_tracking(
    tx: &mut Tx,
    ports: &Ports,
    order: Uuid,
    id: Uuid,
    input: TrackingInput,
) -> Result<OrderFulfillment> {
    let number = match &input.tracking_number {
        Some(raw) => Some(
            tracking(raw)?
                .ok_or_else(|| WorkflowError::invalid("tracking_number", "is required"))?,
        ),
        None => None,
    };
    let carrier = match &input.carrier {
        Some(Some(raw)) => Some(normalized("carrier", raw)?),
        Some(None) => Some(None),
        None => None,
    };
    let (_, f) = lock(tx, ports, order, id).await?;
    if f.status == "canceled" {
        return Err(refused(
            "not_editable",
            "a canceled fulfillment cannot be edited",
        ));
    }
    if number.is_none() && carrier.is_none() {
        return Ok(f);
    }
    upsert_delivery(tx, &f, number, carrier).await?;
    if f.status == "delivered" {
        exec(
            tx,
            "UPDATE deliveries SET status = 'delivered', delivered_at = COALESCE(delivered_at, now()) \
             WHERE store_id = $1 AND fulfillment_id = $2",
            vec![id.into()],
        )
        .await?;
    }
    exec(
        tx,
        "UPDATE fulfillments SET lock_version = lock_version + 1, updated_at = now() \
         WHERE store_id = $1 AND id = $2",
        vec![id.into()],
    )
    .await?;
    load(tx, order, id).await
}

pub async fn mark_delivered(
    tx: &mut Tx,
    ports: &Ports,
    order: Uuid,
    id: Uuid,
) -> Result<OrderFulfillment> {
    let (_, f) = lock(tx, ports, order, id).await?;
    match f.status.as_str() {
        "delivered" => return Ok(f),
        "fulfilled" => {}
        _ => {
            return Err(refused(
                "invalid_transition",
                "only a fulfilled fulfillment can be delivered",
            ));
        }
    }
    exec(
        tx,
        "UPDATE deliveries SET status = 'delivered', delivered_at = COALESCE(delivered_at, now()), \
         updated_at = now() WHERE store_id = $1 AND fulfillment_id = $2",
        vec![id.into()],
    )
    .await?;
    set_status(tx, id, "delivered", "delivered_at").await?;
    ports.order.refresh_status(tx, ports, order).await?;
    load(tx, order, id).await
}

/// Cancel an unfulfilled fulfillment and release its allocated stock.
pub async fn cancel_fulfillment(
    tx: &mut Tx,
    ports: &Ports,
    order: Uuid,
    id: Uuid,
) -> Result<OrderFulfillment> {
    let (state, f) = lock(tx, ports, order, id).await?;
    match f.status.as_str() {
        "canceled" => return Ok(f),
        "unfulfilled" => {}
        _ => {
            return Err(refused(
                "not_cancellable",
                "only an unfulfilled fulfillment can be canceled",
            ));
        }
    }
    if state.status != "placed" {
        return Err(refused("order_not_placed", "order is not placed"));
    }
    if f.fulfillment_type != "digital" {
        ports
            .inventory
            .deallocate(tx, order, id, &stock(&f))
            .await?;
    }
    set_status(tx, id, "canceled", "canceled_at").await?;
    ports.order.refresh_status(tx, ports, order).await?;
    load(tx, order, id).await
}

/// Cancel every unfulfilled fulfillment of an order whose stock the caller releases.
pub(crate) async fn cancel_for_order(tx: &mut Tx, order: Uuid) -> Result<()> {
    exec(
        tx,
        "UPDATE fulfillments SET status = 'canceled', canceled_at = now(), \
         lock_version = lock_version + 1, updated_at = now() \
         WHERE store_id = $1 AND order_id = $2 AND status = 'unfulfilled'",
        vec![order.into()],
    )
    .await?;
    Ok(())
}
