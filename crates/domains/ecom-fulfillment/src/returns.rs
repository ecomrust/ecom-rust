//! Return request, approval, receipt, restock, and refund.

use ecom_db::Dialect;
use ecom_kernel::Tx;
use ecom_kernel::ports::Ports;
use ecom_kernel::ports::dto::{PostSaleTax, RefundCredit, RefundPlan, StockLine, WorkflowError};
use ecom_types::{CurrencyCode, Money};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::sql::{self, Result, all, exec, one};

const REASONS: [&str; 3] = ["Damaged", "Wrong item", "No longer needed"];

#[derive(Clone, Debug, Serialize)]
pub struct ReturnReason {
    pub id: Uuid,
    pub name: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ReturnLine {
    pub id: Uuid,
    pub fulfillment_item_id: Uuid,
    pub line_item_id: Uuid,
    pub variant_id: Uuid,
    pub quantity: i32,
    pub received_quantity: i32,
    pub resellable_quantity: i32,
    pub pre_tax_amount: String,
    pub included_tax_total: String,
    pub additional_tax_total: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ReturnRecord {
    pub id: Uuid,
    pub number: String,
    pub order_id: Uuid,
    pub stock_location_id: Uuid,
    pub reason_id: Option<Uuid>,
    pub status: String,
    pub currency: String,
    pub memo: Option<String>,
    pub refund_method: Option<String>,
    pub settlement_amount: Option<String>,
    pub settlement_status: Option<String>,
    pub refund_total: String,
    pub refundable_total: String,
    pub restocked: i32,
    pub lines: Vec<ReturnLine>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReturnItemInput {
    pub fulfillment_item_id: Uuid,
    pub quantity: i32,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReturnInput {
    pub items: Vec<ReturnItemInput>,
    pub reason_id: Option<Uuid>,
    pub memo: Option<String>,
    pub stock_location_id: Option<Uuid>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceiveItemInput {
    #[serde(alias = "fulfillment_item_id")]
    pub line_id: Uuid,
    pub quantity: i32,
    pub resellable: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceiveInput {
    pub items: Option<Vec<ReceiveItemInput>>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefundInput {
    pub amount: Option<String>,
    pub refund_method: Option<String>,
}

fn err(code: &'static str, message: &str) -> WorkflowError {
    WorkflowError::new(code, message)
}

fn missing() -> WorkflowError {
    err("not_found", "return was not found")
}

fn currency_of(raw: &str) -> Result<CurrencyCode> {
    CurrencyCode::parse(raw).map_err(|e| err("validation_error", &e.to_string()))
}

fn round(amount: Decimal, currency: CurrencyCode) -> Decimal {
    let mut value = amount;
    value.rescale(currency.exponent());
    value
}

fn share(total: Decimal, quantity: i32, of: i32, currency: CurrencyCode) -> Decimal {
    if of <= 0 {
        return Decimal::ZERO;
    }
    round(total * Decimal::from(quantity) / Decimal::from(of), currency)
}

fn money_text(amount: Decimal, currency: CurrencyCode) -> String {
    sql::money_amount(Money { amount, currency })
}

async fn seed_reasons(tx: &Tx) -> Result<()> {
    for name in REASONS {
        let exists = one(
            tx,
            "SELECT id FROM return_reasons WHERE store_id = $1 AND lower(name) = lower($2)",
            vec![name.into()],
        )
        .await?;
        if exists.is_none() {
            exec(
                tx,
                "INSERT INTO return_reasons (id, store_id, name, active, metadata, created_at, updated_at) \
                 VALUES ($2, $1, $3, $4, '{}', now(), now())",
                vec![Uuid::now_v7().into(), name.into(), true.into()],
            )
            .await?;
        }
    }
    Ok(())
}

pub async fn list_reasons(tx: &Tx) -> Result<Vec<ReturnReason>> {
    seed_reasons(tx).await?;
    let flag = match tx.dialect() {
        Dialect::Postgres => "active",
        Dialect::Sqlite => "active = 1",
    };
    all(
        tx,
        &format!("SELECT id, name FROM return_reasons WHERE store_id = $1 AND {flag} ORDER BY name"),
        vec![],
    )
    .await?
    .iter()
    .map(|row| {
        Ok(ReturnReason {
            id: sql::id(row, "id")?,
            name: sql::text(row, "name")?,
        })
    })
    .collect()
}

fn next_number(id: Uuid) -> String {
    format!("RET{}", &id.simple().to_string()[..10].to_ascii_uppercase())
}

async fn lock_return(tx: &Tx, order: Uuid, id: Uuid) -> Result<()> {
    if tx.dialect() == Dialect::Sqlite {
        exec(
            tx,
            "UPDATE returns SET updated_at = updated_at WHERE store_id = $1 AND order_id = $2 AND id = $3",
            vec![order.into(), id.into()],
        )
        .await?;
    }
    let lock = match tx.dialect() {
        Dialect::Postgres => " FOR UPDATE",
        Dialect::Sqlite => "",
    };
    one(
        tx,
        &format!("SELECT id FROM returns WHERE store_id = $1 AND order_id = $2 AND id = $3{lock}"),
        vec![order.into(), id.into()],
    )
    .await?
    .ok_or_else(missing)?;
    Ok(())
}

fn line_from(tx: &Tx, row: &sea_orm::QueryResult, currency: CurrencyCode) -> Result<ReturnLine> {
    Ok(ReturnLine {
        id: sql::id(row, "id")?,
        fulfillment_item_id: sql::id(row, "fulfillment_item_id")?,
        line_item_id: sql::id(row, "line_item_id")?,
        variant_id: sql::id(row, "variant_id")?,
        quantity: sql::int(row, "quantity")?,
        received_quantity: sql::int(row, "received_quantity")?,
        resellable_quantity: sql::int(row, "resellable_quantity")?,
        pre_tax_amount: money_text(sql::money(tx, row, "pre_tax_amount")?, currency),
        included_tax_total: money_text(sql::money(tx, row, "included_tax_total")?, currency),
        additional_tax_total: money_text(sql::money(tx, row, "additional_tax_total")?, currency),
    })
}

fn line_value(line: &ReturnLine, currency: CurrencyCode) -> Result<Decimal> {
    line_share(line, currency, line.received_quantity)
}

fn line_full(line: &ReturnLine, currency: CurrencyCode) -> Result<Decimal> {
    line_share(line, currency, line.quantity)
}

fn line_share(line: &ReturnLine, currency: CurrencyCode, qty: i32) -> Result<Decimal> {
    let parse = |raw: &str| {
        ecom_types::parse_canonical_amount(raw)
            .map_err(|e| err("validation_error", &e.to_string()))
    };
    let pre = share(parse(&line.pre_tax_amount)?, qty, line.quantity, currency);
    let included = share(parse(&line.included_tax_total)?, qty, line.quantity, currency);
    let additional = share(parse(&line.additional_tax_total)?, qty, line.quantity, currency);
    Ok(pre + included + additional)
}

pub async fn load(tx: &Tx, order: Uuid, id: Uuid) -> Result<ReturnRecord> {
    let row = one(
        tx,
        "SELECT id, number, order_id, stock_location_id, reason_id, status, currency, memo, refund_method, \
         settlement_amount, settlement_status FROM returns WHERE store_id = $1 AND order_id = $2 AND id = $3",
        vec![order.into(), id.into()],
    )
    .await?
    .ok_or_else(missing)?;
    let currency = currency_of(&sql::text(&row, "currency")?)?;
    let lines = all(
        tx,
        "SELECT id, fulfillment_item_id, line_item_id, variant_id, quantity, received_quantity, resellable_quantity, \
         pre_tax_amount, included_tax_total, additional_tax_total FROM return_line_items \
         WHERE store_id = $1 AND return_id = $2 ORDER BY id",
        vec![id.into()],
    )
    .await?
    .iter()
    .map(|line| line_from(tx, line, currency))
    .collect::<Result<Vec<_>>>()?;
    let status = sql::text(&row, "status")?;
    let received = status == "received" || status == "refunded";
    let mut total = Decimal::ZERO;
    for line in &lines {
        total += if received {
            line_value(line, currency)?
        } else {
            line_full(line, currency)?
        };
    }
    let settlement = match sql::money(tx, &row, "settlement_amount") {
        Ok(amount) => Some(money_text(amount, currency)),
        Err(_) => None,
    };
    let refunded = settlement
        .as_ref()
        .and_then(|s| ecom_types::parse_canonical_amount(s).ok())
        .unwrap_or(Decimal::ZERO);
    let pending = pending_refunds(tx, sql::id(&row, "id")?).await?;
    Ok(ReturnRecord {
        id: sql::id(&row, "id")?,
        number: sql::text(&row, "number")?,
        order_id: sql::id(&row, "order_id")?,
        stock_location_id: sql::id(&row, "stock_location_id")?,
        reason_id: sql::opt_id(&row, "reason_id")?,
        status,
        currency: currency.as_str().into(),
        memo: sql::opt_text(&row, "memo")?,
        refund_method: sql::opt_text(&row, "refund_method")?,
        settlement_amount: settlement,
        settlement_status: sql::opt_text(&row, "settlement_status")?,
        refund_total: money_text(total, currency),
        refundable_total: money_text((total - refunded - pending).max(Decimal::ZERO), currency),
        restocked: lines.iter().map(|l| l.resellable_quantity).sum(),
        lines,
    })
}

async fn pending_refunds(tx: &Tx, id: Uuid) -> Result<Decimal> {
    let rows = all(
        tx,
        "SELECT amount FROM refunds WHERE store_id = $1 AND return_id = $2 AND status NOT IN ('completed', 'failed')",
        vec![id.into()],
    )
    .await?;
    let mut total = Decimal::ZERO;
    for row in rows {
        total += sql::money(tx, &row, "amount")?;
    }
    Ok(total)
}

fn all_received(record: &ReturnRecord) -> bool {
    record.lines.iter().all(|line| line.received_quantity >= line.quantity)
}

fn full_total(record: &ReturnRecord) -> Result<Decimal> {
    let currency = currency_of(&record.currency)?;
    let mut total = Decimal::ZERO;
    for line in &record.lines {
        total += line_full(line, currency)?;
    }
    Ok(total)
}

async fn refund_attempt(tx: &Tx, refund: Uuid) -> Result<Option<String>> {
    let row = one(
        tx,
        "SELECT metadata::text AS metadata FROM refunds WHERE store_id = $1 AND id = $2",
        vec![refund.into()],
    )
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(sql::json(&row, "metadata")?
        .get("refund_attempt")
        .and_then(|value| value.as_str())
        .map(str::to_string))
}

async fn completed_refunds(tx: &Tx, id: Uuid) -> Result<Decimal> {
    let rows = all(
        tx,
        "SELECT amount FROM refunds WHERE store_id = $1 AND return_id = $2 AND status = 'completed'",
        vec![id.into()],
    )
    .await?;
    let mut total = Decimal::ZERO;
    for row in rows {
        total += sql::money(tx, &row, "amount")?;
    }
    Ok(total)
}

async fn credited_for_return(tx: &Tx, id: Uuid) -> Result<Decimal> {
    let rows = all(
        tx,
        "SELECT amount FROM store_credits WHERE store_id = $1 AND originator_type = 'return' AND originator_id = $2 AND deleted_at IS NULL",
        vec![id.into()],
    )
    .await?;
    let mut total = Decimal::ZERO;
    for row in rows {
        total += sql::money(tx, &row, "amount")?;
    }
    Ok(total)
}

async fn settled_amount(current: &ReturnRecord) -> Result<Decimal> {
    match current.settlement_amount.as_deref() {
        Some(raw) => ecom_types::parse_canonical_amount(raw).map_err(|e| err("validation_error", &e.to_string())),
        None => Ok(Decimal::ZERO),
    }
}

pub async fn list(tx: &Tx, order: Uuid) -> Result<Vec<ReturnRecord>> {
    let ids = all(
        tx,
        "SELECT id FROM returns WHERE store_id = $1 AND order_id = $2 ORDER BY created_at, id",
        vec![order.into()],
    )
    .await?;
    let mut out = Vec::new();
    for row in ids {
        out.push(load(tx, order, sql::id(&row, "id")?).await?);
    }
    Ok(out)
}

async fn returnable(tx: &Tx, fulfillment_item: Uuid) -> Result<(i32, Uuid, Uuid, Uuid, String)> {
    let row = one(
        tx,
        "SELECT i.id, i.quantity, i.line_item_id, i.variant_id, i.status, f.status AS fulfillment_status, f.stock_location_id \
         FROM fulfillment_items i JOIN fulfillments f ON f.store_id = i.store_id AND f.id = i.fulfillment_id \
         WHERE i.store_id = $1 AND i.id = $2",
        vec![fulfillment_item.into()],
    )
    .await?
    .ok_or_else(|| err("item_not_on_order", "item is not on this order"))?;
    if sql::text(&row, "status")? != "shipped" && sql::text(&row, "status")? != "returned" {
        return Err(err("not_shipped", "only shipped units can be returned"));
    }
    let taken: i32 = one(
        tx,
        "SELECT CAST(COALESCE(SUM(l.quantity), 0) AS INTEGER) AS n FROM return_line_items l \
         JOIN returns r ON r.store_id = l.store_id AND r.id = l.return_id \
         WHERE l.store_id = $1 AND l.fulfillment_item_id = $2 AND r.status <> 'canceled'",
        vec![fulfillment_item.into()],
    )
    .await?
    .map(|r| sql::int(&r, "n"))
    .transpose()?
    .unwrap_or(0);
    Ok((
        sql::int(&row, "quantity")? - taken,
        sql::id(&row, "line_item_id")?,
        sql::id(&row, "variant_id")?,
        sql::id(&row, "stock_location_id")?,
        sql::text(&row, "fulfillment_status")?,
    ))
}

/// Create a return. `staff` skips the market return window.
pub async fn create(
    tx: &mut Tx,
    ports: &Ports,
    order: Uuid,
    input: ReturnInput,
    staff: bool,
) -> Result<ReturnRecord> {
    let state = ports.order.lock(tx, order).await?;
    if state.status == "draft" {
        return Err(err("order_not_placed", "order is not placed"));
    }
    if state.status == "canceled" {
        return Err(err("order_canceled", "order is canceled"));
    }
    if input.items.is_empty() {
        return Err(err("no_items_to_return", "choose at least one item"));
    }
    seed_reasons(tx).await?;
    if let Some(reason) = input.reason_id {
        one(
            tx,
            "SELECT id FROM return_reasons WHERE store_id = $1 AND id = $2",
            vec![reason.into()],
        )
        .await?
        .ok_or_else(|| err("not_found", "return reason was not found"))?;
    }
    if !staff {
        let window = one(
            tx,
            "SELECT m.return_window_days FROM orders o \
             JOIN markets m ON m.store_id = o.store_id AND (m.id = o.market_id OR m.is_default) \
             WHERE o.store_id = $1 AND o.id = $2 \
             ORDER BY CASE WHEN m.id = o.market_id THEN 0 ELSE 1 END LIMIT 1",
            vec![order.into()],
        )
        .await?;
        let days = match window {
            Some(row) => sql::opt_int(&row, "return_window_days")?,
            None => Some(30),
        };
        if let Some(days) = days {
            let closed = match tx.dialect() {
                Dialect::Postgres => format!(
                    "SELECT (completed_at + interval '{days} days') < now() AS closed FROM orders WHERE store_id = $1 AND id = $2"
                ),
                Dialect::Sqlite => format!(
                    "SELECT datetime(completed_at, '+{days} days') < datetime('now') AS closed FROM orders WHERE store_id = $1 AND id = $2"
                ),
            };
            if one(tx, &closed, vec![order.into()])
                .await?
                .is_some_and(|r| sql::flag(&r, "closed").unwrap_or(false))
            {
                return Err(err("outside_return_window", "the return window has closed"));
            }
        }
    }
    let header = one(
        tx,
        "SELECT currency FROM orders WHERE store_id = $1 AND id = $2",
        vec![order.into()],
    )
    .await?
    .ok_or_else(|| err("not_found", "order was not found"))?;
    let currency = currency_of(&sql::text(&header, "currency")?)?;
    let id = Uuid::now_v7();
    let mut location = input.stock_location_id;
    let mut prepared = Vec::new();
    for item in &input.items {
        if item.quantity <= 0 {
            return Err(err("invalid_quantity", "quantity is invalid"));
        }
        let owner = one(
            tx,
            "SELECT order_id FROM fulfillment_items WHERE store_id = $1 AND id = $2",
            vec![item.fulfillment_item_id.into()],
        )
        .await?
        .ok_or_else(|| err("item_not_on_order", "item is not on this order"))?;
        if sql::id(&owner, "order_id")? != order {
            return Err(err("item_not_on_order", "item is not on this order"));
        }
        let (left, line, variant, loc, _) = returnable(tx, item.fulfillment_item_id).await?;
        if item.quantity > left {
            return Err(err(
                "quantity_exceeds_returnable",
                "quantity exceeds what can still be returned",
            ));
        }
        location.get_or_insert(loc);
        let amounts = one(
            tx,
            "SELECT quantity, price, discount_total, included_tax_total, additional_tax_total FROM line_items \
             WHERE store_id = $1 AND id = $2",
            vec![line.into()],
        )
        .await?
        .ok_or_else(|| err("item_not_on_order", "item is not on this order"))?;
        let line_qty = sql::int(&amounts, "quantity")?;
        let discounted = sql::money(tx, &amounts, "price")? * Decimal::from(line_qty)
            - sql::money(tx, &amounts, "discount_total")?.abs();
        let included = sql::money(tx, &amounts, "included_tax_total")?;
        let additional = sql::money(tx, &amounts, "additional_tax_total")?;
        prepared.push((
            item.fulfillment_item_id,
            line,
            variant,
            item.quantity,
            share(discounted - included, item.quantity, line_qty, currency),
            share(included, item.quantity, line_qty, currency),
            share(additional, item.quantity, line_qty, currency),
        ));
    }
    let location = location.ok_or_else(|| err("no_items_to_return", "choose at least one item"))?;
    if one(
        tx,
        "SELECT id FROM stock_locations WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
        vec![location.into()],
    )
    .await?
    .is_none()
    {
        return Err(WorkflowError::invalid(
            "stock_location_id",
            "is not a location in this store",
        ));
    }
    let number = next_number(id);
    let memo = input
        .memo
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string);
    exec(
        tx,
        "INSERT INTO returns (id, store_id, number, order_id, stock_location_id, reason_id, status, currency, memo, metadata, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, $6, 'requested', $7, $8, '{}', now(), now())",
        vec![
            id.into(),
            number.into(),
            order.into(),
            location.into(),
            input.reason_id.into(),
            currency.as_str().into(),
            memo.into(),
        ],
    )
    .await?;
    let mut taxes = Vec::new();
    for (fi, line, variant, quantity, pre, included, additional) in prepared {
        let line_id = Uuid::now_v7();
        exec(
            tx,
            "INSERT INTO return_line_items (id, store_id, return_id, fulfillment_item_id, line_item_id, variant_id, quantity, \
             pre_tax_amount, included_tax_total, additional_tax_total, created_at, updated_at) \
             VALUES ($2, $1, $3, $4, $5, $6, $7, $8, $9, $10, now(), now())",
            vec![
                line_id.into(),
                id.into(),
                fi.into(),
                line.into(),
                variant.into(),
                quantity.into(),
                pre.into(),
                included.into(),
                additional.into(),
            ],
        )
        .await?;
        if !included.is_zero() {
            taxes.push(PostSaleTax {
                line_item_id: line,
                return_line_item_id: line_id,
                amount: money_text(included, currency),
                included: true,
                currency: currency.as_str().into(),
            });
        }
        if !additional.is_zero() {
            taxes.push(PostSaleTax {
                line_item_id: line,
                return_line_item_id: line_id,
                amount: money_text(additional, currency),
                included: false,
                currency: currency.as_str().into(),
            });
        }
    }
    ports
        .pricing
        .write_post_sale_tax(tx, order, id, &taxes)
        .await?;
    tx.emit("return.requested", &serde_json::json!({ "return_id": id, "order_id": order }).to_string())
        .await
        .map_err(sql::db_err)?;
    load(tx, order, id).await
}

pub async fn approve(tx: &mut Tx, ports: &Ports, order: Uuid, id: Uuid) -> Result<ReturnRecord> {
    ports.order.lock(tx, order).await?;
    lock_return(tx, order, id).await?;
    let current = load(tx, order, id).await?;
    if current.status == "approved" {
        return Ok(current);
    }
    if current.status != "requested" {
        return Err(err("not_approvable", "return cannot be approved"));
    }
    exec(
        tx,
        "UPDATE returns SET status = 'approved', approved_at = now(), updated_at = now() \
         WHERE store_id = $1 AND id = $2",
        vec![id.into()],
    )
    .await?;
    tx.emit("return.approved", &serde_json::json!({ "return_id": id, "order_id": order }).to_string())
        .await
        .map_err(sql::db_err)?;
    load(tx, order, id).await
}

pub async fn cancel(tx: &mut Tx, ports: &Ports, order: Uuid, id: Uuid, reason: Option<String>) -> Result<ReturnRecord> {
    ports.order.lock(tx, order).await?;
    lock_return(tx, order, id).await?;
    let current = load(tx, order, id).await?;
    if current.status == "canceled" {
        return Ok(current);
    }
    if current.status != "requested" && current.status != "approved" {
        return Err(err("not_cancelable", "return cannot be canceled"));
    }
    exec(
        tx,
        "UPDATE returns SET status = 'canceled', cancel_reason = $3, canceled_at = now(), updated_at = now() \
         WHERE store_id = $1 AND id = $2",
        vec![id.into(), reason.into()],
    )
    .await?;
    ports.pricing.clear_post_sale_tax(tx, id).await?;
    tx.emit("return.canceled", &serde_json::json!({ "return_id": id, "order_id": order }).to_string())
        .await
        .map_err(sql::db_err)?;
    load(tx, order, id).await
}

pub async fn receive(
    tx: &mut Tx,
    ports: &Ports,
    order: Uuid,
    id: Uuid,
    input: ReceiveInput,
) -> Result<ReturnRecord> {
    ports.order.lock(tx, order).await?;
    lock_return(tx, order, id).await?;
    let current = load(tx, order, id).await?;
    if current.status != "approved" && current.status != "received" {
        return Err(err("not_approved", "return is not approved"));
    }
    let planned: Vec<(Uuid, i32, bool)> = match input.items {
        Some(items) => items
            .into_iter()
            .map(|item| (item.line_id, item.quantity, item.resellable.unwrap_or(true)))
            .collect(),
        None => current
            .lines
            .iter()
            .map(|line| (line.id, line.quantity - line.received_quantity, true))
            .filter(|(_, qty, _)| *qty > 0)
            .collect(),
    };
    if planned.iter().all(|(_, qty, _)| *qty <= 0) {
        if current.status == "received" {
            return Ok(current);
        }
        return Err(err("no_items_received", "no units were received"));
    }
    let mut restock = Vec::new();
    let mut applied = false;
    for (line_id, quantity, resellable) in planned {
        if quantity < 0 {
            return Err(err("invalid_quantity", "quantity is invalid"));
        }
        if quantity == 0 {
            continue;
        }
        let line = current
            .lines
            .iter()
            .find(|line| line.id == line_id || line.fulfillment_item_id == line_id)
            .ok_or_else(|| err("item_not_on_record", "item is not on this return"))?;
        if line.received_quantity + quantity > line.quantity {
            if line.received_quantity >= quantity {
                continue;
            }
            return Err(err("invalid_quantity", "quantity exceeds the return"));
        }
        applied = true;
        let add_resell = if resellable { quantity } else { 0 };
        exec(
            tx,
            "UPDATE return_line_items SET received_quantity = received_quantity + $3, \
             resellable_quantity = resellable_quantity + $4, updated_at = now() \
             WHERE store_id = $1 AND id = $2",
            vec![line.id.into(), quantity.into(), add_resell.into()],
        )
        .await?;
        if add_resell > 0 {
            restock.push(StockLine {
                variant_id: line.variant_id,
                quantity: add_resell,
                location_id: Some(current.stock_location_id),
            });
        }
        let received_all = one(
            tx,
            "SELECT CAST(COALESCE(SUM(received_quantity), 0) AS INTEGER) AS n FROM return_line_items \
             WHERE store_id = $1 AND fulfillment_item_id = $2",
            vec![line.fulfillment_item_id.into()],
        )
        .await?
        .map(|r| sql::int(&r, "n"))
        .transpose()?
        .unwrap_or(0);
        let shipped = one(
            tx,
            "SELECT quantity FROM fulfillment_items WHERE store_id = $1 AND id = $2",
            vec![line.fulfillment_item_id.into()],
        )
        .await?
        .map(|r| sql::int(&r, "quantity"))
        .transpose()?
        .unwrap_or(0);
        if received_all >= shipped {
            exec(
                tx,
                "UPDATE fulfillment_items SET status = 'returned', updated_at = now() WHERE store_id = $1 AND id = $2",
                vec![line.fulfillment_item_id.into()],
            )
            .await?;
        }
    }
    if !applied {
        if current.status == "received" {
            return Ok(current);
        }
        return Err(err("no_items_received", "no units were received"));
    }
    if !restock.is_empty() {
        ports
            .inventory
            .restock(tx, order, &restock, "return_restock")
            .await?;
    }
    exec(
        tx,
        "UPDATE returns SET status = 'received', received_at = COALESCE(received_at, now()), updated_at = now() \
         WHERE store_id = $1 AND id = $2",
        vec![id.into()],
    )
    .await?;
    tx.emit("return.received", &serde_json::json!({ "return_id": id, "order_id": order }).to_string())
        .await
        .map_err(sql::db_err)?;
    ports.order.refresh_status(tx, ports, order).await?;
    load(tx, order, id).await
}

/// Prepare a refund inside the caller's transaction. Returns reserved refund ids.
pub async fn prepare_refund(
    tx: &mut Tx,
    ports: &Ports,
    order: Uuid,
    id: Uuid,
    input: RefundInput,
) -> Result<(ReturnRecord, Vec<Uuid>)> {
    ports.order.lock(tx, order).await?;
    lock_return(tx, order, id).await?;
    let current = load(tx, order, id).await?;
    if current.status == "refunded" && current.settlement_status.as_deref() != Some("failed") {
        return Ok((current, Vec::new()));
    }
    if current.status != "received" && !(current.status == "refunded" && current.settlement_status.as_deref() == Some("failed")) {
        return Err(err("not_received", "return has not been received"));
    }
    let currency = currency_of(&current.currency)?;
    let refundable = ecom_types::parse_canonical_amount(&current.refundable_total)
        .map_err(|e| err("validation_error", &e.to_string()))?;
    if refundable <= Decimal::ZERO {
        return Ok((current, Vec::new()));
    }
    let amount = match input.amount.as_deref() {
        Some(raw) => {
            let parsed = ecom_types::parse_canonical_amount(raw.trim())
                .map_err(|_| WorkflowError::invalid("amount", "amount is invalid"))?;
            Money::parse(&parsed.normalize().to_string(), currency)
                .map_err(|_| WorkflowError::invalid("amount", "amount is invalid"))?
                .amount
        }
        None => refundable,
    };
    if amount <= Decimal::ZERO {
        return Err(err("refund_amount_required", "refund amount is required"));
    }
    if amount > refundable {
        return Err(err("refund_exceeds_balance", "refund exceeds the return total"));
    }
    let method = input
        .refund_method
        .as_deref()
        .unwrap_or("original_payment")
        .trim()
        .to_ascii_lowercase();
    if method != "original_payment" && method != "store_credit" {
        return Err(WorkflowError::invalid("refund_method", "refund method is invalid"));
    }
    let amount_text = money_text(amount, currency);
    let settled = settled_amount(&current).await? + amount;
    if method == "store_credit" {
        let room = ports.payment.refund_room(tx, order).await?;
        let room = ecom_types::parse_canonical_amount(&room.amount)
            .map_err(|e| err("validation_error", &e.to_string()))?;
        if amount > room {
            return Err(err(
                "refund_amount_exceeds_balance",
                "refund exceeds the remaining balance",
            ));
        }
        let customer = ports
            .order
            .customer_of(tx, order)
            .await?
            .ok_or_else(|| err("customer_required", "store credit needs a customer"))?;
        ports
            .pricing
            .issue_refund_credit(
                tx,
                &RefundCredit {
                    customer,
                    amount: amount_text.clone(),
                    currency: currency.as_str().into(),
                    order,
                    record: id,
                },
            )
            .await?;
        let done = all_received(&current) && settled >= full_total(&current)?;
        exec(
            tx,
            "UPDATE returns SET status = $3, refunded_at = CASE WHEN $3 = 'refunded' THEN now() ELSE refunded_at END, \
             refund_method = $4, settlement_amount = $5, settlement_status = 'completed', updated_at = now() \
             WHERE store_id = $1 AND id = $2",
            vec![
                id.into(),
                if done { "refunded" } else { "received" }.into(),
                method.into(),
                settled.into(),
            ],
        )
        .await?;
        tx.emit(
            "return.refund_completed",
            &serde_json::json!({ "order_id": order, "amount": amount_text }).to_string(),
        )
        .await
        .map_err(sql::db_err)?;
        return Ok((load(tx, order, id).await?, Vec::new()));
    }
    let ids = ports
        .payment
        .reserve_refunds(
            tx,
            &RefundPlan {
                order,
                amount: amount_text,
                tax: None,
                payment: None,
                reason: None,
                return_id: Some(id),
            },
        )
        .await?;
    exec(
        tx,
        "UPDATE returns SET status = 'received', refund_method = $3, \
         settlement_status = 'pending', updated_at = now() \
         WHERE store_id = $1 AND id = $2",
        vec![id.into(), method.into()],
    )
    .await?;
    Ok((load(tx, order, id).await?, ids))
}

pub async fn refund_settled(tx: &mut Tx, refund: Uuid) -> Result<()> {
    let row = one(
        tx,
        "SELECT return_id, order_id FROM refunds WHERE store_id = $1 AND id = $2",
        vec![refund.into()],
    )
    .await?;
    let Some(row) = row else {
        return Ok(());
    };
    let Some(return_id) = sql::opt_id(&row, "return_id")? else {
        return Ok(());
    };
    let order = sql::id(&row, "order_id")?;
    lock_return(tx, order, return_id).await?;
    let pending_rows = all(
        tx,
        "SELECT id FROM refunds WHERE store_id = $1 AND return_id = $2 AND status NOT IN ('completed', 'failed')",
        vec![return_id.into()],
    )
    .await?;
    if !pending_rows.is_empty() {
        return Ok(());
    }
    let attempt = refund_attempt(tx, refund).await?;
    let rows = all(
        tx,
        "SELECT id, status, amount, currency, metadata::text AS metadata FROM refunds \
         WHERE store_id = $1 AND return_id = $2",
        vec![return_id.into()],
    )
    .await?;
    let mut refunds = Vec::new();
    for row in rows {
        let same = match &attempt {
            Some(attempt) => sql::json(&row, "metadata")?
                .get("refund_attempt")
                .and_then(|value| value.as_str())
                == Some(attempt.as_str()),
            None => sql::id(&row, "id")? == refund,
        };
        if same {
            refunds.push(row);
        }
    }
    if refunds.is_empty() {
        return Ok(());
    }
    let mut completed = 0;
    let mut failed = 0;
    let mut total = Decimal::ZERO;
    let mut currency = None;
    for item in &refunds {
        match sql::text(item, "status")?.as_str() {
            "completed" => {
                completed += 1;
                let code = currency_of(&sql::text(item, "currency")?)?;
                currency = Some(code);
                total += sql::money(tx, item, "amount")?;
            }
            "failed" => failed += 1,
            _ => {}
        }
    }
    let current = load(tx, order, return_id).await?;
    let return_total = full_total(&current)?;
    let credited = credited_for_return(tx, return_id).await?;
    let completed_all = completed_refunds(tx, return_id).await?;
    if failed == 0 {
        let settled = credited + completed_all;
        let done = all_received(&current) && settled >= return_total;
        exec(
            tx,
            "UPDATE returns SET status = $3, refunded_at = CASE WHEN $3 = 'refunded' THEN now() ELSE NULL END, \
             settlement_amount = $4, settlement_status = 'completed', updated_at = now() \
             WHERE store_id = $1 AND id = $2",
            vec![
                return_id.into(),
                if done { "refunded" } else { "received" }.into(),
                settled.into(),
            ],
        )
        .await?;
        let amount = money_text(total, currency.unwrap_or(CurrencyCode::parse("USD").unwrap()));
        tx.emit(
            "return.refund_completed",
            &serde_json::json!({ "order_id": order, "amount": amount }).to_string(),
        )
        .await
        .map_err(sql::db_err)?;
    } else if completed == 0 {
        let settled = credited + completed_all;
        exec(
            tx,
            "UPDATE returns SET status = 'received', refunded_at = NULL, settlement_amount = $3, settlement_status = NULL, updated_at = now() \
             WHERE store_id = $1 AND id = $2",
            vec![return_id.into(), settled.into()],
        )
        .await?;
    } else {
        let settled = credited + completed_all;
        exec(
            tx,
            "UPDATE returns SET status = 'received', refunded_at = NULL, settlement_amount = $3, settlement_status = 'failed', updated_at = now() \
             WHERE store_id = $1 AND id = $2",
            vec![return_id.into(), settled.into()],
        )
        .await?;
    }
    Ok(())
}
