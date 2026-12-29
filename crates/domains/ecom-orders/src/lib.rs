//! Draft orders from carts, placement, and cancel.

mod sql;

use std::str::FromStr;

use ecom_db::{DbDecimal, Dialect};
use ecom_kernel::ports::dto::{PlacedOrders, PurchaseView, StockLine, WorkflowError};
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
    pub cart_id: Option<Uuid>,
    pub email: Option<String>,
    pub currency: String,
    pub total: String,
    pub total_quantity: i32,
}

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

async fn next_number(tx: &mut Tx) -> Result<String, WorkflowError> {
    let find = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id, value FROM number_sequences WHERE store_id = $1::uuid AND key = 'order' FOR UPDATE"
        }
        Dialect::Sqlite => "SELECT id, value FROM number_sequences WHERE store_id = ? AND key = 'order'",
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            find,
            [uuid_val(tx.dialect(), tx.store_id())],
        ))
        .await
        .map_err(db_err)?;
    let value = if let Some(row) = row {
        let current = row
            .try_get::<i32>("", "value")
            .or_else(|_| row.try_get::<i64>("", "value").map(|v| v as i32))
            .map_err(db_err)?;
        let next = current + 1;
        let id = parse_uuid(tx.dialect(), &row, "id").map_err(parse_err)?;
        let update = match tx.dialect() {
            Dialect::Postgres => {
                "UPDATE number_sequences SET value = $1, updated_at = now() WHERE store_id = $2::uuid AND id = $3::uuid"
            }
            Dialect::Sqlite => {
                "UPDATE number_sequences SET value = ?, updated_at = datetime('now') WHERE store_id = ? AND id = ?"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                update,
                [
                    next.into(),
                    uuid_val(tx.dialect(), tx.store_id()),
                    uuid_val(tx.dialect(), id),
                ],
            ))
            .await
            .map_err(db_err)?;
        next
    } else {
        let id = Uuid::now_v7();
        let insert = match tx.dialect() {
            Dialect::Postgres => {
                "INSERT INTO number_sequences (id, store_id, key, value, created_at, updated_at) \
                 VALUES ($1::uuid, $2::uuid, 'order', 1001, now(), now())"
            }
            Dialect::Sqlite => {
                "INSERT INTO number_sequences (id, store_id, key, value, created_at, updated_at) \
                 VALUES (?, ?, 'order', 1001, datetime('now'), datetime('now'))"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                insert,
                [
                    uuid_val(tx.dialect(), id),
                    uuid_val(tx.dialect(), tx.store_id()),
                ],
            ))
            .await
            .map_err(db_err)?;
        1001
    };
    Ok(format!("R{value}"))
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
    let number = next_number(tx).await?;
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
             WHERE store_id = $2::uuid AND cart_id = $3::uuid"
        }
        Dialect::Sqlite => {
            "UPDATE payments SET cart_id = NULL, order_id = ?, updated_at = datetime('now'), \
             status = CASE WHEN status = 'failed' THEN 'checkout' ELSE status END \
             WHERE store_id = ? AND cart_id = ?"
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
    Ok(PlacedOrders { order_id })
}

fn opt_uuid_val(
    dialect: Dialect,
    row: &sea_orm::QueryResult,
    col: &str,
) -> Result<sea_orm::Value, WorkflowError> {
    match opt_uuid(dialect, row, col).map_err(parse_err)? {
        Some(id) => Ok(uuid_val(dialect, id)),
        None => Ok(sea_orm::Value::Uuid(None)),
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
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id, variant_id, product_id, quantity, currency, price, name, sku, match_key \
             FROM line_items WHERE store_id = $1::uuid AND cart_id = $2::uuid"
        }
        Dialect::Sqlite => {
            "SELECT id, variant_id, product_id, quantity, currency, price, name, sku, match_key \
             FROM line_items WHERE store_id = ? AND cart_id = ?"
        }
    };
    let rows = tx
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), cart_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    for row in rows {
        let line_id = Uuid::now_v7();
        let source = parse_uuid(tx.dialect(), &row, "id").map_err(parse_err)?;
        let insert = match tx.dialect() {
            Dialect::Postgres => {
                "INSERT INTO line_items (id, store_id, order_id, source_line_item_id, variant_id, product_id, quantity, currency, price, name, sku, match_key, created_at, updated_at) \
                 VALUES ($1::uuid, $2::uuid, $3::uuid, $4::uuid, $5::uuid, $6::uuid, $7, $8, CAST($9 AS numeric), $10, $11, $12, now(), now())"
            }
            Dialect::Sqlite => {
                "INSERT INTO line_items (id, store_id, order_id, source_line_item_id, variant_id, product_id, quantity, currency, price, name, sku, match_key, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, datetime('now'), datetime('now'))"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                insert,
                [
                    uuid_val(tx.dialect(), line_id),
                    uuid_val(tx.dialect(), tx.store_id()),
                    uuid_val(tx.dialect(), order_id),
                    uuid_val(tx.dialect(), source),
                    uuid_val(tx.dialect(), parse_uuid(tx.dialect(), &row, "variant_id").map_err(parse_err)?),
                    uuid_val(tx.dialect(), parse_uuid(tx.dialect(), &row, "product_id").map_err(parse_err)?),
                    row.try_get::<i32>("", "quantity").map_err(db_err)?.into(),
                    row.try_get::<String>("", "currency").map_err(db_err)?.into(),
                    money_copy(tx.dialect(), &row, "price")?,
                    row.try_get::<String>("", "name").map_err(db_err)?.into(),
                    row.try_get::<Option<String>>("", "sku").ok().flatten().into(),
                    bytes(&row, "match_key").map_err(parse_err)?.into(),
                ],
            ))
            .await
            .map_err(db_err)?;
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
        Some(row) => Some(PlacedOrders {
            order_id: parse_uuid(tx.dialect(), &row, "id").map_err(parse_err)?,
        }),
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

async fn stock_lines(tx: &Tx, order_id: Uuid) -> Result<Vec<StockLine>, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT variant_id, quantity FROM line_items WHERE store_id = $1::uuid AND order_id = $2::uuid"
        }
        Dialect::Sqlite => {
            "SELECT variant_id, quantity FROM line_items WHERE store_id = ? AND order_id = ?"
        }
    };
    let rows = tx
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), order_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    let mut items = Vec::new();
    for row in rows {
        items.push(StockLine {
            variant_id: parse_uuid(tx.dialect(), &row, "variant_id").map_err(parse_err)?,
            quantity: row.try_get("", "quantity").map_err(db_err)?,
        });
    }
    Ok(items)
}

pub async fn complete_order(
    tx: &mut Tx,
    ports: &Ports,
    order_id: Uuid,
) -> Result<PlacedOrders, WorkflowError> {
    let status = lock_status(tx, order_id).await?;
    if status == "placed" {
        return Ok(PlacedOrders { order_id });
    }
    if status != "draft" {
        return Err(WorkflowError::new("not_cancellable", "order cannot be placed"));
    }
    let items = stock_lines(tx, order_id).await?;
    ports.inventory.allocate(tx, order_id, &items).await?;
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
                uuid_val(tx.dialect(), order_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(PlacedOrders { order_id })
}

pub async fn load_order(tx: &Tx, order_id: Uuid) -> Result<OrderBody, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id, number, status, payment_status, cart_id, email, currency, total, total_quantity \
             FROM orders WHERE store_id = $1::uuid AND id = $2::uuid AND status <> 'draft'"
        }
        Dialect::Sqlite => {
            "SELECT id, number, status, payment_status, cart_id, email, currency, total, total_quantity \
             FROM orders WHERE store_id = ? AND id = ? AND status <> 'draft'"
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
    Ok(OrderBody {
        id: parse_uuid(tx.dialect(), &row, "id").map_err(parse_err)?,
        number: row.try_get("", "number").map_err(db_err)?,
        status: row.try_get("", "status").map_err(db_err)?,
        payment_status: row.try_get("", "payment_status").map_err(db_err)?,
        cart_id: opt_uuid(tx.dialect(), &row, "cart_id").map_err(parse_err)?,
        email: row.try_get::<Option<String>>("", "email").ok().flatten(),
        currency: row.try_get("", "currency").map_err(db_err)?,
        total: money_text(tx.dialect(), &row, "total")?,
        total_quantity: row.try_get("", "total_quantity").map_err(db_err)?,
    })
}

pub async fn list_orders(tx: &Tx) -> Result<Vec<OrderBody>, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id, number, status, payment_status, cart_id, email, currency, total, total_quantity \
             FROM orders WHERE store_id = $1::uuid AND status <> 'draft' ORDER BY created_at DESC"
        }
        Dialect::Sqlite => {
            "SELECT id, number, status, payment_status, cart_id, email, currency, total, total_quantity \
             FROM orders WHERE store_id = ? AND status <> 'draft' ORDER BY created_at DESC"
        }
    };
    let rows = tx
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [uuid_val(tx.dialect(), tx.store_id())],
        ))
        .await
        .map_err(db_err)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(OrderBody {
            id: parse_uuid(tx.dialect(), &row, "id").map_err(parse_err)?,
            number: row.try_get("", "number").map_err(db_err)?,
            status: row.try_get("", "status").map_err(db_err)?,
            payment_status: row.try_get("", "payment_status").map_err(db_err)?,
            cart_id: opt_uuid(tx.dialect(), &row, "cart_id").map_err(parse_err)?,
            email: row.try_get::<Option<String>>("", "email").ok().flatten(),
            currency: row.try_get("", "currency").map_err(db_err)?,
            total: money_text(tx.dialect(), &row, "total")?,
            total_quantity: row.try_get("", "total_quantity").map_err(db_err)?,
        });
    }
    Ok(out)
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
    let status = lock_status(tx, order_id).await?;
    if ecom_payments_in_flight(tx, order_id).await? {
        return Err(WorkflowError::new(
            "payment_in_flight",
            "payment is still processing",
        ));
    }
    if status != "placed" {
        return Err(WorkflowError::new("not_cancellable", "order cannot be canceled"));
    }
    ports.inventory.release(tx, order_id).await?;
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
    load_order(tx, order_id).await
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

#[async_trait::async_trait]
impl OrderPort for Orders {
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

    async fn complete(&self, tx: &mut Tx, id: Uuid) -> Result<PlacedOrders, WorkflowError> {
        let status = status_of(tx, id).await?;
        if status == "placed" {
            return Ok(PlacedOrders { order_id: id });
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
        Ok(PlacedOrders { order_id: id })
    }

    async fn order(&self, tx: &Tx, id: Uuid) -> Result<PurchaseView, WorkflowError> {
        let body = load_order(tx, id).await?;
        Ok(PurchaseView {
            id: body.id,
            currency: body.currency,
            email: body.email,
            company_id: None,
        })
    }
}
