//! Draft orders from carts, placement, and cancel.

mod sql;

use std::str::FromStr;

use ecom_db::{DbDecimal, Dialect};
use ecom_kernel::ports::dto::{FulfillmentSummary, PurchaseRef, OrderState, PlacedOrders, PurchaseView, WorkflowError};
use ecom_kernel::ports::{OrderPort, Ports};
use ecom_kernel::Tx;
use rust_decimal::Decimal;
use sea_orm::{ConnectionTrait, Statement};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use sql::{backend, bytes, opt_uuid, parse_uuid, uuid_val};

pub fn name() -> &'static str {
    "ecom-orders"
}

pub struct Orders;

#[derive(Clone, Debug)]
pub struct OrderBody {
    pub id: Uuid,
    pub number: String,
    pub status: String,
    pub payment_status: String,
    pub fulfillment_status: Option<String>,
    pub cart_id: Option<Uuid>,
    pub channel_id: Uuid,
    pub company_id: Option<Uuid>,
    pub po_number: Option<String>,
    pub email: Option<String>,
    pub currency: String,
    pub total: String,
    pub total_quantity: i32,
    pub item_total: String,
    pub delivery_total: String,
    pub discount_total: String,
    pub additional_tax_total: String,
    pub completed_at: Option<String>,
    pub canceled_at: Option<String>,
    pub created_at: String,
}

pub use ecom_kernel::ports::dto::LineBody;

fn db_err(err: sea_orm::DbErr) -> WorkflowError {
    WorkflowError::new("internal_error", err.to_string())
}

fn parse_err(err: String) -> WorkflowError {
    WorkflowError::new("internal_error", err)
}

fn money_text(dialect: Dialect, row: &sea_orm::QueryResult, col: &str) -> Result<String, WorkflowError> {
    match dialect {
        Dialect::Postgres => {
            let raw = row
                .try_get::<String>("", col)
                .or_else(|_| row.try_get::<Decimal>("", col).map(|d| d.normalize().to_string()))
                .map_err(db_err)?;
            Ok(trim_amount(&raw))
        }
        Dialect::Sqlite => {
            let stored: i64 = row.try_get("", col).map_err(db_err)?;
            Ok(trim_amount(
                &DbDecimal::<4>::from_sqlite_integer(stored)
                    .0
                    .normalize()
                    .to_string(),
            ))
        }
    }
}

fn trim_amount(raw: &str) -> String {
    let parsed = Decimal::from_str(raw).unwrap_or(Decimal::ZERO);
    let mut text = parsed.normalize().to_string();
    if !text.contains('.') {
        text.push_str(".00");
    }
    text
}

fn token_hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

fn token_matches(token: &str, stored: &[u8]) -> bool {
    let computed = token_hash(token);
    if computed.len() != stored.len() {
        return false;
    }
    computed
        .iter()
        .zip(stored)
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        == 0
}

pub async fn create_from_cart(tx: &mut Tx, cart_id: Uuid) -> Result<PlacedOrders, WorkflowError> {
    if let Some(existing) = for_cart(tx, cart_id).await? {
        return Ok(existing);
    }
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT channel_id, market_id, token_hash, currency, locale, customer_id, company_id, email, \
             ship_address_id, bill_address_id, preferred_stock_location_id, coupon_code, gift_card_id, po_number, \
             po_document_file_id, customer_note, accept_marketing, signup_for_an_account, last_ip_address, token_nonce, \
             total_quantity, item_total, delivery_total, discount_total, manual_discount_total, fee_total, \
             included_tax_total, additional_tax_total, adjustment_total, total, payment_total, delivery_method_id \
             FROM carts WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        Dialect::Sqlite => {
            "SELECT channel_id, market_id, token_hash, currency, locale, customer_id, company_id, email, \
             ship_address_id, bill_address_id, preferred_stock_location_id, coupon_code, gift_card_id, po_number, \
             po_document_file_id, customer_note, accept_marketing, signup_for_an_account, last_ip_address, token_nonce, \
             total_quantity, item_total, delivery_total, discount_total, manual_discount_total, fee_total, \
             included_tax_total, additional_tax_total, adjustment_total, total, payment_total, delivery_method_id \
             FROM carts WHERE store_id = ? AND id = ?"
        }
    };
    let cart = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), cart_id),
            ],
        ))
        .await
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("not_found", "cart was not found"))?;
    let order_id = Uuid::now_v7();
    let number = tx
        .next_number("order", "R")
        .await
        .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
    let token_hash = bytes(&cart, "token_hash").map_err(parse_err)?;
    let insert = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO orders (id, store_id, channel_id, market_id, token_hash, currency, locale, customer_id, company_id, email, \
             ship_address_id, bill_address_id, preferred_stock_location_id, coupon_code, gift_card_id, po_number, po_document_file_id, \
             customer_note, accept_marketing, signup_for_an_account, last_ip_address, token_nonce, total_quantity, item_total, \
             delivery_total, discount_total, manual_discount_total, fee_total, included_tax_total, additional_tax_total, \
             adjustment_total, total, payment_total, delivery_method_id, number, status, cart_id, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3::uuid, $4::uuid, $5, $6, $7, $8::uuid, $9::uuid, $10, $11::uuid, $12::uuid, $13::uuid, $14, \
             $15::uuid, $16, $17::uuid, $18, $19, $20, $21, $22, $23, CAST($24 AS numeric), CAST($25 AS numeric), CAST($26 AS numeric), \
             CAST($27 AS numeric), CAST($28 AS numeric), CAST($29 AS numeric), CAST($30 AS numeric), CAST($31 AS numeric), CAST($32 AS numeric), \
             CAST($33 AS numeric), $34::uuid, $35, 'draft', $36::uuid, now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO orders (id, store_id, channel_id, market_id, token_hash, currency, locale, customer_id, company_id, email, \
             ship_address_id, bill_address_id, preferred_stock_location_id, coupon_code, gift_card_id, po_number, po_document_file_id, \
             customer_note, accept_marketing, signup_for_an_account, last_ip_address, token_nonce, total_quantity, item_total, \
             delivery_total, discount_total, manual_discount_total, fee_total, included_tax_total, additional_tax_total, \
             adjustment_total, total, payment_total, delivery_method_id, number, status, cart_id, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'draft', ?, datetime('now'), datetime('now'))"
        }
    };
    let channel = parse_uuid(tx.dialect(), &cart, "channel_id").map_err(parse_err)?;
    let market = parse_uuid(tx.dialect(), &cart, "market_id").map_err(parse_err)?;
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            insert,
            [
                uuid_val(tx.dialect(), order_id),
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), channel),
                uuid_val(tx.dialect(), market),
                token_hash.into(),
                cart.try_get::<String>("", "currency").map_err(db_err)?.into(),
                cart.try_get::<String>("", "locale").unwrap_or_else(|_| "en".into()).into(),
                opt_uuid_val(tx.dialect(), &cart, "customer_id")?,
                opt_uuid_val(tx.dialect(), &cart, "company_id")?,
                cart.try_get::<Option<String>>("", "email").ok().flatten().into(),
                opt_uuid_val(tx.dialect(), &cart, "ship_address_id")?,
                opt_uuid_val(tx.dialect(), &cart, "bill_address_id")?,
                opt_uuid_val(tx.dialect(), &cart, "preferred_stock_location_id")?,
                cart.try_get::<Option<String>>("", "coupon_code").ok().flatten().into(),
                opt_uuid_val(tx.dialect(), &cart, "gift_card_id")?,
                cart.try_get::<Option<String>>("", "po_number").ok().flatten().into(),
                opt_uuid_val(tx.dialect(), &cart, "po_document_file_id")?,
                cart.try_get::<Option<String>>("", "customer_note").ok().flatten().into(),
                bool_val(tx.dialect(), &cart, "accept_marketing"),
                bool_val(tx.dialect(), &cart, "signup_for_an_account"),
                cart.try_get::<Option<String>>("", "last_ip_address").ok().flatten().into(),
                bytes(&cart, "token_nonce").unwrap_or_else(|_| vec![0; 16]).into(),
                cart.try_get::<i32>("", "total_quantity").unwrap_or(0).into(),
                money_copy(tx.dialect(), &cart, "item_total")?,
                money_copy(tx.dialect(), &cart, "delivery_total")?,
                money_copy(tx.dialect(), &cart, "discount_total")?,
                money_copy(tx.dialect(), &cart, "manual_discount_total")?,
                money_copy(tx.dialect(), &cart, "fee_total")?,
                money_copy(tx.dialect(), &cart, "included_tax_total")?,
                money_copy(tx.dialect(), &cart, "additional_tax_total")?,
                money_copy(tx.dialect(), &cart, "adjustment_total")?,
                money_copy(tx.dialect(), &cart, "total")?,
                money_copy(tx.dialect(), &cart, "payment_total")?,
                opt_uuid_val(tx.dialect(), &cart, "delivery_method_id")?,
                number.into(),
                uuid_val(tx.dialect(), cart_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    copy_lines(tx, cart_id, order_id).await?;
    // A new draft is a new attempt, so a previously declined payment is ready again.
    let move_pay = match tx.dialect() {
        Dialect::Postgres => {
            "UPDATE payments SET cart_id = NULL, order_id = $1::uuid, updated_at = now(), \
             status = CASE WHEN status = 'failed' THEN 'checkout' ELSE status END \
             WHERE store_id = $2::uuid AND cart_id = $3::uuid AND status <> 'void'"
        }
        Dialect::Sqlite => {
            "UPDATE payments SET cart_id = NULL, order_id = ?, updated_at = datetime('now'), \
             status = CASE WHEN status = 'failed' THEN 'checkout' ELSE status END \
             WHERE store_id = ? AND cart_id = ? AND status <> 'void'"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            move_pay,
            [
                uuid_val(tx.dialect(), order_id),
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), cart_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(PlacedOrders::one(order_id))
}

fn opt_uuid_val(
    dialect: Dialect,
    row: &sea_orm::QueryResult,
    col: &str,
) -> Result<sea_orm::Value, WorkflowError> {
    // Cached prepared statements need the same bind type whether or not the id is present.
    match opt_uuid(dialect, row, col).map_err(parse_err)? {
        Some(id) => Ok(uuid_val(dialect, id)),
        None => Ok(match dialect {
            Dialect::Postgres => sea_orm::Value::String(None),
            Dialect::Sqlite => sea_orm::Value::Bytes(None),
        }),
    }
}

fn bool_val(dialect: Dialect, row: &sea_orm::QueryResult, col: &str) -> sea_orm::Value {
    let flag = row
        .try_get::<bool>("", col)
        .or_else(|_| row.try_get::<i32>("", col).map(|v| v != 0))
        .unwrap_or(false);
    match dialect {
        Dialect::Postgres => flag.into(),
        Dialect::Sqlite => (if flag { 1 } else { 0 }).into(),
    }
}

fn money_copy(
    dialect: Dialect,
    row: &sea_orm::QueryResult,
    col: &str,
) -> Result<sea_orm::Value, WorkflowError> {
    match dialect {
        Dialect::Postgres => {
            let raw = money_text(dialect, row, col)?;
            Ok(raw.into())
        }
        Dialect::Sqlite => {
            let stored: i64 = row.try_get("", col).unwrap_or(0);
            Ok(stored.into())
        }
    }
}

async fn copy_lines(tx: &mut Tx, cart_id: Uuid, order_id: Uuid) -> Result<(), WorkflowError> {
    let dialect = tx.dialect();
    let rows = tx
        .conn()
        .query_all_raw(ids_statement(
            dialect,
            "SELECT id FROM line_items WHERE store_id = $1 AND cart_id = $2 ORDER BY id",
            &[tx.store_id(), cart_id],
        ))
        .await
        .map_err(db_err)?;
    let copied = "variant_id, product_id, quantity, currency, price, name, sku, options_text, match_key, \
                  tax_category_id, discount_total, manual_discount_total, fee_total, included_tax_total, \
                  additional_tax_total, adjustment_total, pre_tax_amount";
    let sql = format!(
        "INSERT INTO line_items (id, store_id, order_id, source_line_item_id, {copied}, created_at, updated_at) \
         SELECT $3, store_id, $4, id, {copied}, now(), now() FROM line_items WHERE store_id = $1 AND id = $2"
    );
    let sql = match dialect {
        Dialect::Postgres => sql.replace("$3", "$3::uuid").replace("$4", "$4::uuid"),
        Dialect::Sqlite => sql.replace("now()", "datetime('now')"),
    };
    for row in rows {
        let source = parse_uuid(dialect, &row, "id").map_err(parse_err)?;
        let ids = [tx.store_id(), source, Uuid::now_v7(), order_id];
        tx.conn().execute_raw(ids_statement(dialect, &sql, &ids)).await.map_err(db_err)?;
    }
    Ok(())
}

pub async fn for_cart(tx: &Tx, cart_id: Uuid) -> Result<Option<PlacedOrders>, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM orders WHERE store_id = $1::uuid AND cart_id = $2::uuid"
        }
        Dialect::Sqlite => "SELECT id FROM orders WHERE store_id = ? AND cart_id = ?",
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), cart_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(match row {
        Some(row) => Some(PlacedOrders::one(
            parse_uuid(tx.dialect(), &row, "id").map_err(parse_err)?,
        )),
        None => None,
    })
}

/// Lock the order before any stock level, the same order checkout finalize uses.
async fn lock_status(tx: &mut Tx, order_id: Uuid) -> Result<String, WorkflowError> {
    let values = [
        uuid_val(tx.dialect(), tx.store_id()),
        uuid_val(tx.dialect(), order_id),
    ];
    if tx.dialect() == Dialect::Sqlite {
        // A SQLite SELECT takes no lock, so write the row to take the write lock first.
        let touch = Statement::from_sql_and_values(
            backend(Dialect::Sqlite),
            "UPDATE orders SET updated_at = updated_at WHERE store_id = ? AND id = ?",
            values,
        );
        tx.conn().execute_raw(touch).await.map_err(db_err)?;
        return status_of(tx, order_id).await;
    }
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            "SELECT status FROM orders WHERE store_id = $1::uuid AND id = $2::uuid FOR UPDATE",
            values,
        ))
        .await
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("not_found", "order was not found"))?;
    row.try_get("", "status").map_err(db_err)
}

pub async fn status_of(tx: &Tx, order_id: Uuid) -> Result<String, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => "SELECT status FROM orders WHERE store_id = $1::uuid AND id = $2::uuid",
        Dialect::Sqlite => "SELECT status FROM orders WHERE store_id = ? AND id = ?",
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), order_id),
            ],
        ))
        .await
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("not_found", "order was not found"))?;
    row.try_get("", "status").map_err(db_err)
}

/// Read orders; `only` narrows to one id and `drafts` lets draft rows through.
async fn read_orders(tx: &Tx, only: Option<Uuid>, drafts: bool) -> Result<Vec<OrderBody>, WorkflowError> {
    let filter = match (only.is_some(), drafts) {
        (true, false) => " AND id = $2 AND status <> 'draft'",
        (true, true) => " AND id = $2",
        (false, false) => " AND status <> 'draft'",
        (false, true) => "",
    };
    select_orders(tx, &format!("{filter} ORDER BY created_at DESC, id DESC"), only.as_slice()).await
}

async fn select_orders(tx: &Tx, tail: &str, args: &[Uuid]) -> Result<Vec<OrderBody>, WorkflowError> {
    let dialect = tx.dialect();
    let stamp = |col: &str| format!("{} AS {col}", ecom_db::dialect::rfc3339_expr(dialect, col));
    let sql = format!(
        "SELECT id, number, status, payment_status, fulfillment_status, cart_id, channel_id, company_id, po_number, email, currency, total, total_quantity, \
         item_total, delivery_total, discount_total, additional_tax_total, {}, {}, {} \
         FROM orders WHERE store_id = $1{tail}",
        stamp("completed_at"),
        stamp("canceled_at"),
        stamp("created_at"),
    );
    let ids: Vec<Uuid> = std::iter::once(tx.store_id()).chain(args.iter().copied()).collect();
    let rows = tx.conn().query_all_raw(ids_statement(dialect, &sql, &ids)).await.map_err(db_err)?;
    rows.iter()
        .map(|row| {
            let text = |col: &str| row.try_get::<String>("", col).map_err(db_err);
            let opt = |col: &str| row.try_get::<Option<String>>("", col).map_err(db_err);
            Ok(OrderBody {
                id: parse_uuid(dialect, row, "id").map_err(parse_err)?,
                number: text("number")?,
                status: text("status")?,
                payment_status: text("payment_status")?,
                fulfillment_status: opt("fulfillment_status")?,
                cart_id: opt_uuid(dialect, row, "cart_id").map_err(parse_err)?,
                channel_id: parse_uuid(dialect, row, "channel_id").map_err(parse_err)?,
                company_id: opt_uuid(dialect, row, "company_id").map_err(parse_err)?,
                po_number: opt("po_number")?,
                email: opt("email")?,
                currency: text("currency")?,
                total: money_text(dialect, row, "total")?,
                total_quantity: row.try_get("", "total_quantity").map_err(db_err)?,
                item_total: money_text(dialect, row, "item_total")?,
                delivery_total: money_text(dialect, row, "delivery_total")?,
                discount_total: money_text(dialect, row, "discount_total")?,
                additional_tax_total: money_text(dialect, row, "additional_tax_total")?,
                completed_at: opt("completed_at")?,
                canceled_at: opt("canceled_at")?,
                created_at: text("created_at")?,
            })
        })
        .collect()
}

fn ids_statement(dialect: Dialect, sql: &str, ids: &[Uuid]) -> Statement {
    let text = match dialect {
        Dialect::Postgres => sql
            .replace("$1", "$1::uuid")
            .replace("$2", "$2::uuid")
            .replace("$3", "$3::uuid")
            .replace("$4", "$4::uuid"),
        Dialect::Sqlite => sql.replace('$', "?"),
    };
    let values: Vec<sea_orm::Value> = ids.iter().map(|id| uuid_val(dialect, *id)).collect();
    Statement::from_sql_and_values(backend(dialect), text, values)
}

fn missing() -> WorkflowError {
    WorkflowError::new("not_found", "order was not found")
}

pub async fn load_order(tx: &Tx, order_id: Uuid) -> Result<OrderBody, WorkflowError> {
    read_orders(tx, Some(order_id), false).await?.pop().ok_or_else(missing)
}

/// Staff also see drafts while their payment is processing.
async fn admin_orders(tx: &Tx, ports: &Ports, only: Option<Uuid>) -> Result<Vec<OrderBody>, WorkflowError> {
    visible_orders(tx, ports, read_orders(tx, only, true).await?).await
}

async fn visible_orders(tx: &Tx, ports: &Ports, orders: Vec<OrderBody>) -> Result<Vec<OrderBody>, WorkflowError> {
    if !orders.iter().any(|order| order.status == "draft") {
        return Ok(orders);
    }
    let processing = ports.payment.processing_owners(tx).await?;
    Ok(orders
        .into_iter()
        .filter(|order| order.status != "draft" || processing.contains(&order.id))
        .map(|mut order| {
            if order.status == "draft" {
                order.payment_status = "processing".into();
            }
            order
        })
        .collect())
}

pub async fn admin_order(tx: &Tx, ports: &Ports, order_id: Uuid) -> Result<OrderBody, WorkflowError> {
    admin_orders(tx, ports, Some(order_id)).await?.pop().ok_or_else(missing)
}

pub async fn admin_list_orders(tx: &Tx, ports: &Ports) -> Result<Vec<OrderBody>, WorkflowError> {
    admin_orders(tx, ports, None).await
}

/// Staff orders of one customer.
pub async fn admin_customer_orders(tx: &Tx, ports: &Ports, customer: Uuid) -> Result<Vec<OrderBody>, WorkflowError> {
    let orders = select_orders(tx, " AND customer_id = $2 ORDER BY created_at DESC, id DESC", &[customer]).await?;
    visible_orders(tx, ports, orders).await
}

/// A customer's placed orders, newest first, and the cursor of the next page.
pub async fn customer_orders(
    tx: &Tx,
    customer: Uuid,
    channel: Uuid,
    cursor: Option<Uuid>,
    limit: i32,
) -> Result<(Vec<OrderBody>, Option<Uuid>), WorkflowError> {
    let mut args = vec![customer, channel];
    let mut tail = " AND customer_id = $2 AND channel_id = $3 AND status <> 'draft'".to_string();
    if let Some(cursor) = cursor {
        args.push(cursor);
        tail.push_str(" AND id < $4");
    }
    tail.push_str(&format!(" ORDER BY id DESC LIMIT {}", limit + 1));
    let mut orders = select_orders(tx, &tail, &args).await?;
    let more = orders.len() > limit as usize;
    orders.truncate(limit as usize);
    let next = if more { orders.last().map(|o| o.id) } else { None };
    Ok((orders, next))
}

/// The order's own line snapshots, so later catalog edits and deletes leave them intact.
pub async fn order_lines(tx: &Tx, order_id: Uuid) -> Result<Vec<LineBody>, WorkflowError> {
    let dialect = tx.dialect();
    let sql = "SELECT id, variant_id, product_id, quantity, price, name, sku, options_text FROM line_items \
               WHERE store_id = $1 AND order_id = $2 ORDER BY id";
    let rows = tx
        .conn()
        .query_all_raw(ids_statement(dialect, sql, &[tx.store_id(), order_id]))
        .await
        .map_err(db_err)?;
    rows.iter()
        .map(|row| {
            let id = |col: &str| parse_uuid(dialect, row, col).map_err(parse_err);
            let opt = |col: &str| -> Result<Option<String>, WorkflowError> {
                let value = row.try_get::<Option<String>>("", col).map_err(db_err)?;
                Ok(value.filter(|value| !value.is_empty()))
            };
            let quantity: i32 = row.try_get("", "quantity").map_err(db_err)?;
            let price = money_text(dialect, row, "price")?;
            let unit = Decimal::from_str(&price).unwrap_or(Decimal::ZERO);
            Ok(LineBody {
                id: id("id")?,
                variant_id: id("variant_id")?,
                product_id: id("product_id")?,
                quantity,
                amount: trim_amount(&(unit * Decimal::from(quantity)).to_string()),
                price,
                name: row.try_get("", "name").map_err(db_err)?,
                sku: opt("sku")?,
                options_text: opt("options_text")?.unwrap_or_default(),
                seller_id: None,
            })
        })
        .collect()
}

pub async fn authorize_shopper(
    tx: &Tx,
    order_id: Uuid,
    token: Option<&str>,
    customer_id: Option<Uuid>,
) -> Result<(), WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT token_hash, customer_id, status FROM orders WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        Dialect::Sqlite => {
            "SELECT token_hash, customer_id, status FROM orders WHERE store_id = ? AND id = ?"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), order_id),
            ],
        ))
        .await
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("not_found", "order was not found"))?;
    if let Some(customer_id) = customer_id {
        if opt_uuid(tx.dialect(), &row, "customer_id").map_err(parse_err)? == Some(customer_id) {
            return Ok(());
        }
    }
    if let Some(token) = token {
        let stored = bytes(&row, "token_hash").map_err(parse_err)?;
        if token_matches(token, &stored) {
            return Ok(());
        }
    }
    Err(WorkflowError::new("not_found", "order was not found"))
}

pub async fn cancel_order(
    tx: &mut Tx,
    ports: &Ports,
    order_id: Uuid,
) -> Result<OrderBody, WorkflowError> {
    cancel(tx, ports, order_id, false).await
}

/// A shopper may cancel only while no captured money is held.
pub async fn shopper_cancel_order(
    tx: &mut Tx,
    ports: &Ports,
    order_id: Uuid,
) -> Result<OrderBody, WorkflowError> {
    cancel(tx, ports, order_id, true).await
}

async fn cancel(
    tx: &mut Tx,
    ports: &Ports,
    order_id: Uuid,
    shopper: bool,
) -> Result<OrderBody, WorkflowError> {
    let status = lock_status(tx, order_id).await?;
    ports.payment.release_stale_claims(tx, order_id).await?;
    if ecom_payments_in_flight(tx, order_id).await? {
        return Err(WorkflowError::new(
            "payment_in_flight",
            "payment is still processing",
        ));
    }
    if status != "placed" {
        return Err(WorkflowError::new("not_cancellable", "order cannot be canceled"));
    }
    if shopper {
        let held = balance(tx, order_id).await?;
        if held.captured - held.refunded > Decimal::ZERO {
            return Err(WorkflowError::new("not_cancellable", "a paid order cannot be canceled"));
        }
    }
    let shipped = ports.fulfillment.status_summary(tx, order_id).await?;
    if shipped.statuses.iter().any(|s| s == "fulfilled" || s == "delivered") {
        return Err(WorkflowError::new("not_cancellable", "a fulfilled order cannot be canceled"));
    }
    // Checkout edits lock payments before stock levels, so cancel takes them in that order too.
    ports.payment.void_pending(tx, order_id).await?;
    // The canceled order keeps its discount, fee, and tax rows as its record.
    ports.pricing.release_purchase(tx, PurchaseRef::Order(order_id)).await?;
    ports.inventory.release(tx, order_id).await?;
    tx.enqueue(ecom_kernel::ports::SETTLE_CANCELLATION, &format!("{{\"order_id\":\"{order_id}\"}}"))
        .await
        .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "UPDATE orders SET status = 'canceled', canceled_at = now(), payment_status = 'voided', updated_at = now() \
             WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        Dialect::Sqlite => {
            "UPDATE orders SET status = 'canceled', canceled_at = datetime('now'), payment_status = 'voided', updated_at = datetime('now') \
             WHERE store_id = ? AND id = ?"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), order_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    ports.fulfillment.cancel_for_order(tx, order_id).await?;
    ports.order.refresh_status(tx, ports, order_id).await?;
    refresh_payment_status(tx, order_id).await?;
    let body = load_order(tx, order_id).await?;
    emit_order(tx, ecom_kernel::ports::ORDER_CANCELED, &body).await?;
    Ok(body)
}

/// A money amount at its currency's number of decimals.
fn priced(raw: &str, currency: &str) -> Result<String, WorkflowError> {
    let currency = ecom_types::CurrencyCode::parse(currency).map_err(|e| parse_err(e.to_string()))?;
    let mut value = Decimal::from_str(raw).map_err(|e| parse_err(e.to_string()))?;
    value.rescale(currency.exponent());
    Ok(value.to_string())
}

async fn emit_order(tx: &mut Tx, name: &str, order: &OrderBody) -> Result<(), WorkflowError> {
    let mut payload = serde_json::json!({
        "order_id": order.id,
        "number": order.number,
        "status": order.status,
        "payment_status": order.payment_status,
        "currency": order.currency,
        "total": priced(&order.total, &order.currency)?,
        "notify_customer": true,
    });
    if name == ecom_kernel::ports::ORDER_PLACED {
        let mut products: Vec<Uuid> = order_lines(tx, order.id).await?.into_iter().map(|l| l.product_id).collect();
        products.sort();
        products.dedup();
        payload["product_ids"] = serde_json::json!(products);
    }
    tx.emit(name, &payload.to_string())
        .await
        .map_err(|e| parse_err(e.to_string()))?;
    Ok(())
}

async fn ecom_payments_in_flight(tx: &Tx, order_id: Uuid) -> Result<bool, WorkflowError> {
    // Orders must not depend on the payments crate. Read the payment row here.
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM payments WHERE store_id = $1::uuid AND order_id = $2::uuid AND status = 'processing' LIMIT 1"
        }
        Dialect::Sqlite => {
            "SELECT id FROM payments WHERE store_id = ? AND order_id = ? AND status = 'processing' LIMIT 1"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), order_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(row.is_some())
}

fn fulfillment_status(order: &str, summary: &FulfillmentSummary) -> Option<&'static str> {
    if summary.statuses.is_empty() {
        return None;
    }
    if summary.backordered {
        return Some("backorder");
    }
    let live: Vec<&str> = summary
        .statuses
        .iter()
        .map(String::as_str)
        .filter(|status| *status != "canceled")
        .collect();
    Some(match live.first() {
        None if order == "canceled" => "canceled",
        None => "unfulfilled",
        Some(first) if live.iter().all(|status| status == first) => match *first {
            "fulfilled" => "fulfilled",
            "delivered" => "delivered",
            _ => "unfulfilled",
        },
        Some(_) => "partial",
    })
}

/// Whether completed payments and payments awaiting a manual capture fall short of the total.
async fn unpaid(tx: &Tx, order_id: Uuid, payment_status: &str, total: Decimal) -> Result<bool, WorkflowError> {
    short_of(tx, order_id, payment_status, total, false).await
}

/// Whether captured payments and gateway authorizations cover the total. Offline promises do not.
async fn funds_held(
    tx: &Tx,
    order_id: Uuid,
    payment_status: &str,
    total: Decimal,
) -> Result<bool, WorkflowError> {
    Ok(!short_of(tx, order_id, payment_status, total, true).await?)
}

async fn short_of(
    tx: &Tx,
    order_id: Uuid,
    payment_status: &str,
    total: Decimal,
    held: bool,
) -> Result<bool, WorkflowError> {
    if total <= Decimal::ZERO {
        return Ok(false);
    }
    let dialect = tx.dialect();
    let ids = [tx.store_id(), order_id];
    let rows = tx
        .conn()
        .query_all_raw(ids_statement(
            dialect,
            "SELECT p.amount, p.status, p.operation, p.previous_status, m.capture_method, m.provider FROM payments p \
             LEFT JOIN payment_methods m ON m.store_id = p.store_id AND m.id = p.payment_method_id \
             WHERE p.store_id = $1 AND p.order_id = $2 AND p.unapplied_at IS NULL",
            &ids,
        ))
        .await
        .map_err(db_err)?;
    if rows.is_empty() {
        return Ok(!matches!(payment_status, "paid" | "overcharged" | "partially_refunded"));
    }
    let amount = |row: &sea_orm::QueryResult| {
        Decimal::from_str(&money_text(dialect, row, "amount")?).map_err(|e| parse_err(e.to_string()))
    };
    let mut covered = Decimal::ZERO;
    for row in &rows {
        let status: String = row.try_get("", "status").map_err(db_err)?;
        let capture: Option<String> = row.try_get("", "capture_method").map_err(db_err)?;
        if held {
            let provider: Option<String> = row.try_get("", "provider").map_err(db_err)?;
            let operation: Option<String> = row.try_get("", "operation").map_err(db_err)?;
            let previous: Option<String> = row.try_get("", "previous_status").map_err(db_err)?;
            let gateway = provider.as_deref().is_some_and(|p| {
                !matches!(
                    p,
                    "ecom.payments" | "ecom.payments:offline" | "payment:offline" | "offline"
                )
            });
            let holds = match status.as_str() {
                "completed" => true,
                "pending" => gateway,
                // A capture under way still holds the authorization it started from.
                "processing" => {
                    gateway
                        && operation.as_deref() == Some("capture")
                        && previous.as_deref() == Some("pending")
                }
                _ => false,
            };
            if holds {
                covered += amount(row)?;
            }
            continue;
        }
        match status.as_str() {
            "completed" => covered += amount(row)?,
            "pending" if matches!(capture.as_deref(), None | Some("manual" | "on_dispatch")) => covered += amount(row)?,
            // Money in motion is not counted until it settles.
            _ => {}
        }
    }
    let refunds = tx
        .conn()
        .query_all_raw(ids_statement(
            dialect,
            "SELECT r.amount FROM refunds r JOIN payments p ON p.store_id = r.store_id AND p.id = r.payment_id \
             WHERE r.store_id = $1 AND p.order_id = $2 AND r.status <> 'failed' AND p.status = 'completed'",
            &ids,
        ))
        .await
        .map_err(db_err)?;
    let mut refunded = Decimal::ZERO;
    for row in &refunds {
        refunded += amount(row)?;
    }
    // A partial refund leaves the order payable; returning all of it does not.
    if refunded > Decimal::ZERO && covered - refunded <= Decimal::ZERO {
        return Ok(true);
    }
    Ok(covered < total)
}

struct Balance {
    captured: Decimal,
    authorized: Decimal,
    refunded: Decimal,
}

async fn balance(tx: &Tx, id: Uuid) -> Result<Balance, WorkflowError> {
    let dialect = tx.dialect();
    let ids = [tx.store_id(), id];
    let amount = |row: &sea_orm::QueryResult| {
        Decimal::from_str(&money_text(dialect, row, "amount")?).map_err(|e| parse_err(e.to_string()))
    };
    let mut out = Balance { captured: Decimal::ZERO, authorized: Decimal::ZERO, refunded: Decimal::ZERO };
    let payments = tx
        .conn()
        .query_all_raw(ids_statement(
            dialect,
            "SELECT amount, status FROM payments WHERE store_id = $1 AND order_id = $2 AND unapplied_at IS NULL",
            &ids,
        ))
        .await
        .map_err(db_err)?;
    for row in &payments {
        match row.try_get::<String>("", "status").map_err(db_err)?.as_str() {
            "completed" => out.captured += amount(row)?,
            "pending" => out.authorized += amount(row)?,
            _ => {}
        }
    }
    let refunds = tx
        .conn()
        .query_all_raw(ids_statement(
            dialect,
            "SELECT r.amount FROM refunds r JOIN payments p ON p.store_id = r.store_id AND p.id = r.payment_id \
             WHERE r.store_id = $1 AND p.order_id = $2 AND r.status = 'completed' AND p.status = 'completed'",
            &ids,
        ))
        .await
        .map_err(db_err)?;
    for row in &refunds {
        out.refunded += amount(row)?;
    }
    Ok(out)
}

async fn refresh_payment_status(tx: &mut Tx, id: Uuid) -> Result<(), WorkflowError> {
    write_payment_status(tx, id).await?;
    let body = read_orders(tx, Some(id), true)
        .await?
        .pop()
        .ok_or_else(missing)?;
    if body.status != "placed" {
        return Ok(());
    }
    let waiting = tx
        .conn()
        .query_one_raw(ids_statement(
            tx.dialect(),
            "SELECT id FROM fulfillments WHERE store_id = $1 AND order_id = $2 \
             AND fulfillment_type = 'digital' AND status = 'unfulfilled' LIMIT 1",
            &[tx.store_id(), id],
        ))
        .await
        .map_err(db_err)?;
    if waiting.is_none() {
        return Ok(());
    }
    let total = Decimal::from_str(&body.total).map_err(|e| parse_err(e.to_string()))?;
    if funds_held(tx, id, &body.payment_status, total).await? {
        tx.enqueue(
            ecom_kernel::ports::AUTO_FULFILL,
            &format!("{{\"order_id\":\"{id}\"}}"),
        )
        .await
        .map_err(|e| parse_err(e.to_string()))?;
    }
    Ok(())
}

async fn write_payment_status(tx: &mut Tx, id: Uuid) -> Result<(), WorkflowError> {
    let dialect = tx.dialect();
    let body = read_orders(tx, Some(id), true).await?.pop().ok_or_else(missing)?;
    if body.status == "draft" {
        return Ok(());
    }
    let total = Decimal::from_str(&body.total).map_err(|e| parse_err(e.to_string()))?;
    let Balance { captured, authorized, refunded } = balance(tx, id).await?;
    let net = captured - refunded;
    let next = if body.status == "canceled" && net <= Decimal::ZERO {
        "voided"
    } else if refunded > Decimal::ZERO && net <= Decimal::ZERO {
        "refunded"
    } else if refunded > Decimal::ZERO {
        "partially_refunded"
    } else if captured.is_zero() && authorized.is_zero() {
        "none"
    } else if captured.is_zero() {
        "authorized"
    } else if net > total {
        "overcharged"
    } else if net == total {
        "paid"
    } else {
        "partially_paid"
    };
    let sql = match dialect {
        Dialect::Postgres => "UPDATE orders SET payment_status = $3 WHERE store_id = $1::uuid AND id = $2::uuid",
        Dialect::Sqlite => "UPDATE orders SET payment_status = ?3 WHERE store_id = ?1 AND id = ?2",
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(dialect),
            sql,
            [uuid_val(dialect, tx.store_id()), uuid_val(dialect, id), next.into()],
        ))
        .await
        .map_err(db_err)?;
    Ok(())
}

#[async_trait::async_trait]
impl OrderPort for Orders {
    async fn state(&self, tx: &Tx, id: Uuid) -> Result<OrderState, WorkflowError> {
        let body = read_orders(tx, Some(id), true).await?.pop().ok_or_else(missing)?;
        let total = Decimal::from_str(&body.total).map_err(|e| parse_err(e.to_string()))?;
        Ok(OrderState {
            unpaid: unpaid(tx, id, &body.payment_status, total).await?,
            funds_held: funds_held(tx, id, &body.payment_status, total).await?,
            status: body.status,
            number: body.number,
        })
    }

    async fn lock(&self, tx: &mut Tx, id: Uuid) -> Result<OrderState, WorkflowError> {
        let status = lock_status(tx, id).await?;
        let body = read_orders(tx, Some(id), true).await?.pop().ok_or_else(missing)?;
        let total = Decimal::from_str(&body.total).map_err(|e| parse_err(e.to_string()))?;
        Ok(OrderState {
            unpaid: unpaid(tx, id, &body.payment_status, total).await?,
            funds_held: funds_held(tx, id, &body.payment_status, total).await?,
            status,
            number: body.number,
        })
    }

    async fn resum(&self, tx: &mut Tx, ports: &Ports, id: Uuid) -> Result<(), WorkflowError> {
        let dialect = tx.dialect();
        let body = read_orders(tx, Some(id), true).await?.pop().ok_or_else(missing)?;
        let invalid = |e: ecom_types::MoneyError| WorkflowError::new("validation_error", e.to_string());
        let currency = ecom_types::CurrencyCode::parse(&body.currency).map_err(invalid)?;
        let money = |raw: &str| -> Result<ecom_types::Money, WorkflowError> {
            let value = Decimal::from_str(raw).map_err(|e| parse_err(e.to_string()))?;
            ecom_types::Money::new(value.normalize(), currency).map_err(invalid)
        };
        let rows = ports.pricing.adjustments(tx, PurchaseRef::Order(id)).await?;
        let list = |values: Vec<&String>| values.into_iter().map(|v| money(v)).collect::<Result<Vec<_>, _>>();
        let sum = |values: &[ecom_types::Money]| {
            values.iter().try_fold(ecom_types::Money::zero(currency), |a, b| a.checked_add(*b)).map_err(invalid)
        };
        let discounts = list(rows.discounts.iter().map(|d| &d.amount).collect())?;
        let fees = list(rows.fees.iter().map(|f| &f.amount).collect())?;
        let exclusive = list(rows.taxes.iter().filter(|t| !t.included).map(|t| &t.amount).collect())?;
        let included = sum(&list(rows.taxes.iter().filter(|t| t.included).map(|t| &t.amount).collect())?)?;
        let folded = ecom_types::fold_totals(money(&body.item_total)?, money(&body.delivery_total)?, &discounts, &fees, &exclusive, included)
            .map_err(invalid)?;
        let (discount, fee, tax) = (sum(&discounts)?, sum(&fees)?, sum(&exclusive)?);
        let adjustment = fee.checked_add(tax).and_then(|a| a.checked_sub(discount)).map_err(invalid)?;
        let columns = [
            ("discount_total", discount),
            ("fee_total", fee),
            ("included_tax_total", included),
            ("additional_tax_total", tax),
            ("adjustment_total", adjustment),
            ("total", folded.total),
        ];
        let mut values = vec![uuid_val(dialect, tx.store_id()), uuid_val(dialect, id)];
        let mut sets = Vec::new();
        for (n, (col, value)) in columns.iter().enumerate() {
            let at = n + 3;
            match dialect {
                Dialect::Postgres => {
                    sets.push(format!("{col} = CAST(${at} AS numeric)"));
                    values.push(value.amount.to_string().into());
                }
                Dialect::Sqlite => {
                    sets.push(format!("{col} = ?{at}"));
                    let stored = DbDecimal::<4>::new(value.amount.normalize())
                        .and_then(|d| d.sqlite_integer())
                        .map_err(|e| WorkflowError::new("validation_error", e))?;
                    values.push(stored.into());
                }
            }
        }
        let sets = sets.join(", ");
        let sql = match dialect {
            Dialect::Postgres => format!("UPDATE orders SET {sets}, lock_version = lock_version + 1, updated_at = now() WHERE store_id = $1::uuid AND id = $2::uuid"),
            Dialect::Sqlite => format!("UPDATE orders SET {sets}, lock_version = lock_version + 1, updated_at = datetime('now') WHERE store_id = ?1 AND id = ?2"),
        };
        tx.conn().execute_raw(Statement::from_sql_and_values(backend(dialect), sql, values)).await.map_err(db_err)?;
        self.refresh_status(tx, ports, id).await?;
        refresh_payment_status(tx, id).await
    }

    async fn refresh_status(&self, tx: &mut Tx, ports: &Ports, id: Uuid) -> Result<(), WorkflowError> {
        let status = status_of(tx, id).await?;
        let summary = ports.fulfillment.status_summary(tx, id).await?;
        let next: Option<String> = fulfillment_status(&status, &summary).map(str::to_string);
        let dialect = tx.dialect();
        let sql = match dialect {
            Dialect::Postgres => "UPDATE orders SET fulfillment_status = $3 WHERE store_id = $1::uuid AND id = $2::uuid",
            Dialect::Sqlite => "UPDATE orders SET fulfillment_status = ?3 WHERE store_id = ?1 AND id = ?2",
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(dialect),
                sql,
                [uuid_val(dialect, tx.store_id()), uuid_val(dialect, id), next.into()],
            ))
            .await
            .map_err(db_err)?;
        Ok(())
    }


    async fn create_from_cart(
        &self,
        tx: &mut Tx,
        cart: &PurchaseView,
    ) -> Result<PlacedOrders, WorkflowError> {
        create_from_cart(tx, cart.id).await
    }

    async fn for_cart(&self, tx: &Tx, cart: Uuid) -> Result<Option<PlacedOrders>, WorkflowError> {
        for_cart(tx, cart).await
    }

    async fn refresh_payment_status(&self, tx: &mut Tx, id: Uuid) -> Result<(), WorkflowError> {
        refresh_payment_status(tx, id).await
    }

    async fn complete(&self, tx: &mut Tx, id: Uuid) -> Result<PlacedOrders, WorkflowError> {
        let status = status_of(tx, id).await?;
        if status == "placed" {
            return Ok(PlacedOrders::one(id));
        }
        if status != "draft" {
            return Err(WorkflowError::new("not_cancellable", "order cannot be placed"));
        }
        let sql = match tx.dialect() {
            Dialect::Postgres => {
                "UPDATE orders SET status = 'placed', completed_at = now(), payment_status = 'authorized', updated_at = now() \
                 WHERE store_id = $1::uuid AND id = $2::uuid"
            }
            Dialect::Sqlite => {
                "UPDATE orders SET status = 'placed', completed_at = datetime('now'), payment_status = 'authorized', updated_at = datetime('now') \
                 WHERE store_id = ? AND id = ?"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                sql,
                [
                    uuid_val(tx.dialect(), tx.store_id()),
                    uuid_val(tx.dialect(), id),
                ],
            ))
            .await
            .map_err(db_err)?;
        write_payment_status(tx, id).await?;
        let body = load_order(tx, id).await?;
        emit_order(tx, ecom_kernel::ports::ORDER_PLACED, &body).await?;
        Ok(PlacedOrders::one(id))
    }

    async fn customer_of(&self, tx: &Tx, id: Uuid) -> Result<Option<Uuid>, WorkflowError> {
        let dialect = tx.dialect();
        let sql = "SELECT customer_id FROM orders WHERE store_id = $1 AND id = $2";
        let row = tx.conn().query_one_raw(ids_statement(dialect, sql, &[tx.store_id(), id])).await.map_err(db_err)?;
        match row {
            Some(row) => opt_uuid(dialect, &row, "customer_id").map_err(parse_err),
            None => Ok(None),
        }
    }

    async fn has_customer_orders(&self, tx: &Tx, customer: Uuid) -> Result<bool, WorkflowError> {
        // Drafts count too, so a checkout in progress keeps its customer.
        let sql = "SELECT id FROM orders WHERE store_id = $1 AND customer_id = $2 LIMIT 1";
        let row = tx.conn().query_one_raw(ids_statement(tx.dialect(), sql, &[tx.store_id(), customer])).await.map_err(db_err)?;
        Ok(row.is_some())
    }

    async fn customers_with_orders(&self, tx: &Tx, customers: &[Uuid]) -> Result<std::collections::HashSet<Uuid>, WorkflowError> {
        if customers.is_empty() {
            return Ok(Default::default());
        }
        let dialect = tx.dialect();
        let cast = if dialect == Dialect::Postgres { "::uuid" } else { "" };
        let mark = if dialect == Dialect::Postgres { "$" } else { "?" };
        let list: Vec<String> = (0..customers.len()).map(|i| format!("{mark}{}{cast}", i + 2)).collect();
        let sql = format!(
            "SELECT DISTINCT customer_id FROM orders WHERE store_id = {mark}1{cast} AND (status <> 'draft' OR cart_id IS NULL) AND customer_id IN ({})",
            list.join(", ")
        );
        let values: Vec<sea_orm::Value> = std::iter::once(tx.store_id()).chain(customers.iter().copied()).map(|id| uuid_val(dialect, id)).collect();
        let rows = tx.conn().query_all_raw(Statement::from_sql_and_values(backend(dialect), sql, values)).await.map_err(db_err)?;
        rows.iter().map(|row| parse_uuid(dialect, row, "customer_id").map_err(parse_err)).collect()
    }

    async fn customer_totals(
        &self,
        tx: &Tx,
        customer: Uuid,
        currency: &str,
    ) -> Result<ecom_kernel::ports::dto::CustomerTotals, WorkflowError> {
        let dialect = tx.dialect();
        let epoch = match dialect {
            Dialect::Postgres => "CAST(FLOOR(EXTRACT(EPOCH FROM completed_at)) AS bigint)",
            Dialect::Sqlite => "CAST(strftime('%s', completed_at) AS INTEGER)",
        };
        let sql = format!(
            "SELECT currency, total, {epoch} AS completed FROM orders \
             WHERE store_id = $1 AND customer_id = $2 AND status = 'placed'"
        );
        let rows = tx.conn().query_all_raw(ids_statement(dialect, &sql, &[tx.store_id(), customer])).await.map_err(db_err)?;
        let mut spent = Decimal::ZERO;
        let mut last: Option<i64> = None;
        for row in &rows {
            if row.try_get::<String>("", "currency").map_err(db_err)? == currency {
                spent += Decimal::from_str(&money_text(dialect, row, "total")?).map_err(|e| parse_err(e.to_string()))?;
            }
            let at: Option<i64> = row.try_get("", "completed").map_err(db_err)?;
            last = last.max(at);
        }
        Ok(ecom_kernel::ports::dto::CustomerTotals {
            orders_count: i32::try_from(rows.len()).unwrap_or(i32::MAX),
            total_spent: spent.normalize().to_string(),
            last_order_completed_at: last,
        })
    }

    async fn email_data(&self, tx: &Tx, id: Uuid) -> Result<Option<ecom_kernel::ports::dto::OrderEmail>, WorkflowError> {
        let Some(body) = read_orders(tx, Some(id), false).await?.pop() else {
            return Ok(None);
        };
        let dialect = tx.dialect();
        let sql = "SELECT customer_id, locale, fee_total FROM orders WHERE store_id = $1 AND id = $2";
        let row = tx
            .conn()
            .query_one_raw(ids_statement(dialect, sql, &[tx.store_id(), id]))
            .await
            .map_err(db_err)?
            .ok_or_else(missing)?;
        Ok(Some(ecom_kernel::ports::dto::OrderEmail {
            customer_id: opt_uuid(dialect, &row, "customer_id").map_err(parse_err)?,
            locale: row.try_get("", "locale").map_err(db_err)?,
            fee_total: money_text(dialect, &row, "fee_total")?,
            lines: order_lines(tx, id).await?,
            number: body.number,
            email: body.email,
            currency: body.currency,
            item_total: body.item_total,
            delivery_total: body.delivery_total,
            discount_total: body.discount_total,
            additional_tax_total: body.additional_tax_total,
            total: body.total,
        }))
    }

    async fn order(&self, tx: &Tx, id: Uuid) -> Result<PurchaseView, WorkflowError> {
        let body = load_order(tx, id).await?;
        Ok(PurchaseView {
            id: body.id,
            currency: body.currency,
            email: body.email,
            company_id: None,
            lines: Vec::new(),
        })
    }
}
