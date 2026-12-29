//! Offline checkout payments. Claims persist before the WASM provider call.

mod sql;

use std::str::FromStr;
use std::sync::Arc;
use std::time::Instant;

use ecom_db::{DbDecimal, Dialect};
use ecom_kernel::ports::dto::{
    MethodOffer, PaymentOutcome, PurchaseView, Requirement, WorkflowError,
};
use ecom_kernel::ports::{PaymentPort, Ports};
use ecom_kernel::{Db, Plugins, TenantContext, Tx};
use rust_decimal::Decimal;
use sea_orm::{ConnectionTrait, Statement};
use uuid::Uuid;

use sql::{backend, opt_uuid, parse_uuid, uuid_val};

pub fn name() -> &'static str {
    "ecom-payments"
}

#[derive(Clone)]
pub struct Payments {
    db: Db,
    plugins: Arc<Plugins>,
}

impl Payments {
    pub fn new(db: Db, plugins: Arc<Plugins>) -> Self {
        Self { db, plugins }
    }
}

#[derive(Clone, Debug)]
pub struct StorePayment {
    pub id: Uuid,
    pub payment_method_id: Uuid,
    pub status: String,
    pub amount: String,
    pub currency: String,
}

fn db_err(err: sea_orm::DbErr) -> WorkflowError {
    WorkflowError::new("internal_error", err.to_string())
}

fn parse_err(err: String) -> WorkflowError {
    WorkflowError::new("internal_error", err)
}

fn money_bind(dialect: Dialect, amount: Decimal) -> Result<sea_orm::Value, WorkflowError> {
    match dialect {
        Dialect::Postgres => Ok(amount.to_string().into()),
        Dialect::Sqlite => {
            let stored = DbDecimal::<4>::new(amount)
                .and_then(|d| d.sqlite_integer())
                .map_err(|e| WorkflowError::new("validation_error", e))?;
            Ok(stored.into())
        }
    }
}

fn money_text(
    dialect: Dialect,
    row: &sea_orm::QueryResult,
    col: &str,
) -> Result<String, WorkflowError> {
    match dialect {
        Dialect::Postgres => {
            let raw = row
                .try_get::<String>("", col)
                .or_else(|_| {
                    row.try_get::<Decimal>("", col)
                        .map(|d| d.normalize().to_string())
                })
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

fn provider_key(provider: &str) -> &str {
    match provider {
        "ecom.payments" | "payment:offline" | "offline" => "offline",
        other => other,
    }
}

/// Create a checkout payment on an open cart.
pub async fn create_for_cart(
    tx: &mut Tx,
    ports: &Ports,
    cart_id: Uuid,
    method_id: Option<Uuid>,
    provider_data: Option<serde_json::Value>,
) -> Result<StorePayment, WorkflowError> {
    ports.cart.lock_for_edit(tx, cart_id).await?;
    let cart_sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT currency, total FROM carts WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        Dialect::Sqlite => "SELECT currency, total FROM carts WHERE store_id = ? AND id = ?",
    };
    let cart = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            cart_sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), cart_id),
            ],
        ))
        .await
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("not_found", "cart was not found"))?;
    let currency: String = cart.try_get("", "currency").map_err(db_err)?;
    let total = money_text(tx.dialect(), &cart, "total")?;
    let amount = Decimal::from_str(&total).unwrap_or(Decimal::ZERO);
    if amount <= Decimal::ZERO {
        return Err(WorkflowError::new("nothing_owed", "nothing is owed"));
    }
    let method_id = match method_id {
        Some(id) => id,
        None => default_method(tx).await?,
    };
    require_method(tx, method_id).await?;
    invalidate_checkout(tx, cart_id).await?;
    let id = Uuid::now_v7();
    let metadata = provider_data.unwrap_or(serde_json::json!({}));
    let insert = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO payments (id, store_id, cart_id, payment_method_id, amount, currency, status, metadata, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3::uuid, $4::uuid, CAST($5 AS numeric), $6, 'checkout', $7::jsonb, now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO payments (id, store_id, cart_id, payment_method_id, amount, currency, status, metadata, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, 'checkout', ?, datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            insert,
            [
                uuid_val(tx.dialect(), id),
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), cart_id),
                uuid_val(tx.dialect(), method_id),
                money_bind(tx.dialect(), amount)?,
                currency.clone().into(),
                metadata.to_string().into(),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(StorePayment {
        id,
        payment_method_id: method_id,
        status: "checkout".into(),
        amount: trim_amount(&total),
        currency,
    })
}

pub async fn transfer_to_order(
    tx: &mut Tx,
    cart_id: Uuid,
    order_id: Uuid,
) -> Result<(), WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "UPDATE payments SET cart_id = NULL, order_id = $1::uuid, updated_at = now() \
             WHERE store_id = $2::uuid AND cart_id = $3::uuid"
        }
        Dialect::Sqlite => {
            "UPDATE payments SET cart_id = NULL, order_id = ?, updated_at = datetime('now') \
             WHERE store_id = ? AND cart_id = ?"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), order_id),
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), cart_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(())
}

pub async fn in_flight(tx: &Tx, order_id: Uuid) -> Result<bool, WorkflowError> {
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

pub async fn wasm_provider_ms(tx: &Tx, order_id: Uuid) -> Result<Option<i32>, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT wasm_provider_ms FROM payments WHERE store_id = $1::uuid AND order_id = $2::uuid ORDER BY created_at DESC LIMIT 1"
        }
        Dialect::Sqlite => {
            "SELECT wasm_provider_ms FROM payments WHERE store_id = ? AND order_id = ? ORDER BY created_at DESC LIMIT 1"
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
    Ok(row.and_then(|row| {
        row.try_get::<Option<i32>>("", "wasm_provider_ms")
            .ok()
            .flatten()
    }))
}

async fn default_method(tx: &Tx) -> Result<Uuid, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM payment_methods WHERE store_id = $1::uuid AND active AND deleted_at IS NULL ORDER BY position, id LIMIT 1"
        }
        Dialect::Sqlite => {
            "SELECT id FROM payment_methods WHERE store_id = ? AND active = 1 AND deleted_at IS NULL ORDER BY position, id LIMIT 1"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [uuid_val(tx.dialect(), tx.store_id())],
        ))
        .await
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("payment_method_unavailable", "no payment method"))?;
    parse_uuid(tx.dialect(), &row, "id").map_err(parse_err)
}

async fn require_method(tx: &Tx, method_id: Uuid) -> Result<(), WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM payment_methods WHERE store_id = $1::uuid AND id = $2::uuid AND active AND deleted_at IS NULL"
        }
        Dialect::Sqlite => {
            "SELECT id FROM payment_methods WHERE store_id = ? AND id = ? AND active = 1 AND deleted_at IS NULL"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), method_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    if row.is_none() {
        return Err(WorkflowError::new(
            "payment_method_unavailable",
            "payment method is unavailable",
        ));
    }
    Ok(())
}

async fn invalidate_checkout(tx: &mut Tx, cart_id: Uuid) -> Result<(), WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "UPDATE payments SET status = 'void', updated_at = now() \
             WHERE store_id = $1::uuid AND cart_id = $2::uuid AND status IN ('checkout', 'failed')"
        }
        Dialect::Sqlite => {
            "UPDATE payments SET status = 'void', updated_at = datetime('now') \
             WHERE store_id = ? AND cart_id = ? AND status IN ('checkout', 'failed')"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), cart_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(())
}

async fn sync_owner(tx: &mut Tx, order_id: Uuid) -> Result<(), WorkflowError> {
    let dialect = tx.dialect();
    let ids = [
        uuid_val(dialect, tx.store_id()),
        uuid_val(dialect, order_id),
    ];
    let sql = match dialect {
        Dialect::Postgres => {
            "SELECT total, currency FROM orders WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        Dialect::Sqlite => "SELECT total, currency FROM orders WHERE store_id = ? AND id = ?",
    };
    let order = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(backend(dialect), sql, ids))
        .await
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("not_found", "order was not found"))?;
    let total = amount(&order, dialect, "total")?;
    let currency: String = order.try_get("", "currency").map_err(db_err)?;

    if dialect == Dialect::Postgres {
        tx.conn()
            .query_all_raw(Statement::from_sql_and_values(
                backend(dialect),
                "SELECT id FROM payments WHERE store_id = $1::uuid AND order_id = $2::uuid FOR UPDATE",
                [uuid_val(dialect, tx.store_id()), uuid_val(dialect, order_id)],
            ))
            .await
            .map_err(db_err)?;
    }
    let payments = load_owner_payments(tx, order_id).await?;
    if payments.iter().any(|payment| payment.status == "failed") {
        return Err(WorkflowError::new("payment_failed", "payment failed"));
    }
    let mut held = Decimal::ZERO;
    for payment in &payments {
        if payment.status != "checkout" && payment.status != "failed" {
            if payment.currency.trim() != currency.trim() {
                return Err(WorkflowError::new(
                    "cart_changed",
                    "payment currency changed",
                ));
            }
            held += Decimal::from_str(&payment.amount).unwrap_or(Decimal::ZERO);
        }
    }
    // The cart may have been edited after the payment was created.
    let mut open = payments
        .iter()
        .filter(|payment| payment.status == "checkout");
    let owed = total - held;
    if let Some(payment) = open.next() {
        if open.next().is_some() || owed <= Decimal::ZERO {
            return Err(WorkflowError::new(
                "cart_changed",
                "payment does not match the order total",
            ));
        }
        let update = match dialect {
            Dialect::Postgres => {
                "UPDATE payments SET amount = CAST($1 AS numeric), currency = $2, updated_at = now() \
                 WHERE store_id = $3::uuid AND id = $4::uuid AND status = 'checkout'"
            }
            Dialect::Sqlite => {
                "UPDATE payments SET amount = ?, currency = ?, updated_at = datetime('now') \
                 WHERE store_id = ? AND id = ? AND status = 'checkout'"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(dialect),
                update,
                [
                    money_bind(dialect, owed)?,
                    currency.clone().into(),
                    uuid_val(dialect, tx.store_id()),
                    uuid_val(dialect, payment.id),
                ],
            ))
            .await
            .map_err(db_err)?;
    }

    let mut covered = Decimal::ZERO;
    for payment in load_owner_payments(tx, order_id).await? {
        if payment.status == "failed" {
            continue;
        }
        if payment.currency.trim() != currency.trim() {
            return Err(WorkflowError::new(
                "cart_changed",
                "payment currency changed",
            ));
        }
        covered += Decimal::from_str(&payment.amount).unwrap_or(Decimal::ZERO);
    }
    if covered != total {
        return Err(WorkflowError::new(
            "cart_changed",
            "payment does not cover the order total",
        ));
    }
    Ok(())
}

fn amount(
    row: &sea_orm::QueryResult,
    dialect: Dialect,
    col: &str,
) -> Result<Decimal, WorkflowError> {
    Decimal::from_str(&money_text(dialect, row, col)?).map_err(|e| parse_err(e.to_string()))
}

struct Claim {
    id: Uuid,
    method_id: Uuid,
    amount: String,
    currency: String,
    metadata: String,
    status: String,
    outcome_unknown: bool,
    provider: String,
    capture_method: Option<String>,
}

async fn load_owner_payments(tx: &Tx, owner: Uuid) -> Result<Vec<Claim>, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT p.id, p.payment_method_id, p.amount, p.currency, p.metadata::text AS metadata, p.status, p.outcome_unknown, m.provider, m.capture_method \
             FROM payments p JOIN payment_methods m ON m.store_id = p.store_id AND m.id = p.payment_method_id \
             WHERE p.store_id = $1::uuid AND (p.order_id = $2::uuid OR p.cart_id = $2::uuid) AND p.status <> 'void'"
        }
        Dialect::Sqlite => {
            "SELECT p.id, p.payment_method_id, p.amount, p.currency, p.metadata AS metadata, p.status, p.outcome_unknown, m.provider, m.capture_method \
             FROM payments p JOIN payment_methods m ON m.store_id = p.store_id AND m.id = p.payment_method_id \
             WHERE p.store_id = ? AND (p.order_id = ? OR p.cart_id = ?) AND p.status <> 'void'"
        }
    };
    let values = if tx.dialect() == Dialect::Postgres {
        vec![
            uuid_val(tx.dialect(), tx.store_id()),
            uuid_val(tx.dialect(), owner),
        ]
    } else {
        vec![
            uuid_val(tx.dialect(), tx.store_id()),
            uuid_val(tx.dialect(), owner),
            uuid_val(tx.dialect(), owner),
        ]
    };
    let rows = tx
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            values,
        ))
        .await
        .map_err(db_err)?;
    let mut out = Vec::new();
    for row in rows {
        let unknown = row
            .try_get::<bool>("", "outcome_unknown")
            .or_else(|_| row.try_get::<i32>("", "outcome_unknown").map(|v| v != 0))
            .unwrap_or(false);
        out.push(Claim {
            id: parse_uuid(tx.dialect(), &row, "id").map_err(parse_err)?,
            method_id: parse_uuid(tx.dialect(), &row, "payment_method_id").map_err(parse_err)?,
            amount: money_text(tx.dialect(), &row, "amount")?,
            currency: row.try_get("", "currency").map_err(db_err)?,
            metadata: row
                .try_get::<String>("", "metadata")
                .unwrap_or_else(|_| "{}".into()),
            status: row.try_get("", "status").map_err(db_err)?,
            outcome_unknown: unknown,
            provider: row.try_get("", "provider").map_err(db_err)?,
            capture_method: row
                .try_get::<Option<String>>("", "capture_method")
                .ok()
                .flatten(),
        });
        let _ = method_id_keep(out.last().unwrap().method_id);
    }
    Ok(out)
}

fn method_id_keep(id: Uuid) -> Uuid {
    id
}

async fn line_stats(tx: &Tx, owner: Uuid) -> Result<(i32, i32, Option<Uuid>), WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT COUNT(*)::bigint AS lines, COALESCE(SUM(quantity), 0)::bigint AS qty FROM line_items \
             WHERE store_id = $1::uuid AND (order_id = $2::uuid OR cart_id = $2::uuid)"
        }
        Dialect::Sqlite => {
            "SELECT COUNT(*) AS lines, COALESCE(SUM(quantity), 0) AS qty FROM line_items \
             WHERE store_id = ? AND (order_id = ? OR cart_id = ?)"
        }
    };
    let values = if tx.dialect() == Dialect::Postgres {
        vec![
            uuid_val(tx.dialect(), tx.store_id()),
            uuid_val(tx.dialect(), owner),
        ]
    } else {
        vec![
            uuid_val(tx.dialect(), tx.store_id()),
            uuid_val(tx.dialect(), owner),
            uuid_val(tx.dialect(), owner),
        ]
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            values,
        ))
        .await
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("internal_error", "line stats missing"))?;
    let lines: i64 = row.try_get("", "lines").map_err(db_err)?;
    let qty: i64 = row.try_get("", "qty").map_err(db_err)?;
    let cart_sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT cart_id FROM orders WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        Dialect::Sqlite => "SELECT cart_id FROM orders WHERE store_id = ? AND id = ?",
    };
    let cart = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            cart_sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), owner),
            ],
        ))
        .await
        .map_err(db_err)?;
    let cart_id = cart
        .as_ref()
        .and_then(|row| opt_uuid(tx.dialect(), row, "cart_id").ok().flatten());
    Ok((lines as i32, qty as i32, cart_id))
}

fn internal(err: ecom_db::DbError) -> WorkflowError {
    WorkflowError::new("internal_error", err.to_string())
}

/// A claim still processing after ten minutes was likely abandoned by a crash.
/// The provider may have charged, so the outcome is unknown.
async fn expire_claim(tx: &Tx, payment_id: Uuid) -> Result<bool, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "UPDATE payments SET outcome_unknown = TRUE, updated_at = now() \
             WHERE store_id = $1::uuid AND id = $2::uuid AND status = 'processing' AND NOT outcome_unknown \
             AND COALESCE(operation_started_at, updated_at) <= now() - interval '10 minutes'"
        }
        Dialect::Sqlite => {
            "UPDATE payments SET outcome_unknown = 1, updated_at = datetime('now') \
             WHERE store_id = ? AND id = ? AND status = 'processing' AND outcome_unknown = 0 \
             AND COALESCE(operation_started_at, updated_at) <= datetime('now', '-10 minutes')"
        }
    };
    let expired = tx
        .conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), payment_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(expired.rows_affected() > 0)
}

impl Payments {
    async fn process_owner(
        &self,
        ctx: &TenantContext,
        owner: Uuid,
    ) -> Result<PaymentOutcome, WorkflowError> {
        let tx = self.db.begin(ctx).await.map_err(internal)?;
        let payments = load_owner_payments(&tx, owner).await?;
        let (lines, qty, cart_id) = line_stats(&tx, owner).await?;
        if payments.is_empty() {
            return Err(WorkflowError::new("no_payment_found", "no payment found"));
        }
        for payment in &payments {
            if payment.status == "processing" {
                // The caller waits outside any transaction for a claim that is still running.
                let outcome_unknown =
                    payment.outcome_unknown || expire_claim(&tx, payment.id).await?;
                tx.commit().await.map_err(internal)?;
                return Ok(PaymentOutcome {
                    status: "processing".into(),
                    outcome_unknown,
                });
            }
        }
        tx.commit().await.map_err(internal)?;
        let mut pending = false;
        for payment in payments {
            if payment.status == "pending" {
                pending = true;
                continue;
            }
            if payment.status == "failed" {
                return Err(WorkflowError::new("payment_failed", "payment failed"));
            }
            if payment.status != "checkout" {
                continue;
            }
            let outcome = self
                .process_one(ctx, owner, &payment, lines, qty, cart_id)
                .await?;
            if outcome.outcome_unknown || outcome.status == "processing" {
                return Ok(outcome);
            }
            if outcome.status == "failed" {
                return Err(WorkflowError::new("payment_failed", "payment failed"));
            }
            if outcome.status == "pending" {
                pending = true;
            }
        }
        Ok(PaymentOutcome {
            status: if pending {
                "pending".into()
            } else {
                "completed".into()
            },
            outcome_unknown: false,
        })
    }

    async fn process_one(
        &self,
        ctx: &TenantContext,
        owner: Uuid,
        payment: &Claim,
        lines: i32,
        qty: i32,
        cart_id: Option<Uuid>,
    ) -> Result<PaymentOutcome, WorkflowError> {
        let operation_id = Uuid::now_v7();
        let operation = if payment.capture_method.as_deref() == Some("checkout") {
            "charge"
        } else {
            "authorize"
        };
        // Claim commits and releases its connection before the provider call,
        // so a crash cannot hide an in-flight payment and the pool stays free.
        let tx = self.db.begin(ctx).await.map_err(internal)?;
        let claim = match tx.dialect() {
            Dialect::Postgres => {
                "UPDATE payments SET status = 'processing', operation = $1, operation_id = $2::uuid, \
                 operation_started_at = now(), operation_sent_at = now(), previous_status = status, \
                 attempt = attempt + 1, outcome_unknown = FALSE, updated_at = now() \
                 WHERE store_id = $3::uuid AND id = $4::uuid AND (order_id = $5::uuid OR cart_id = $5::uuid) AND status = 'checkout'"
            }
            Dialect::Sqlite => {
                "UPDATE payments SET status = 'processing', operation = ?, operation_id = ?, \
                 operation_started_at = datetime('now'), operation_sent_at = datetime('now'), previous_status = status, \
                 attempt = attempt + 1, outcome_unknown = 0, updated_at = datetime('now') \
                 WHERE store_id = ? AND id = ? AND (order_id = ? OR cart_id = ?) AND status = 'checkout'"
            }
        };
        let mut values = vec![
            operation.into(),
            uuid_val(tx.dialect(), operation_id),
            uuid_val(tx.dialect(), tx.store_id()),
            uuid_val(tx.dialect(), payment.id),
            uuid_val(tx.dialect(), owner),
        ];
        if tx.dialect() == Dialect::Sqlite {
            values.push(uuid_val(tx.dialect(), owner));
        }
        let claimed = tx
            .conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                claim,
                values,
            ))
            .await
            .map_err(db_err)?;
        if claimed.rows_affected() == 0 {
            let _ = tx.rollback().await;
            return Ok(PaymentOutcome {
                status: "processing".into(),
                outcome_unknown: false,
            });
        }
        tx.commit().await.map_err(internal)?;

        let input = serde_json::json!({
            "store_id": ctx.store_id().to_string(),
            "payment_id": payment.id.to_string(),
            "amount": payment.amount,
            "currency": payment.currency,
            "provider_data": serde_json::from_str::<serde_json::Value>(&payment.metadata).unwrap_or(serde_json::json!({})),
        })
        .to_string();
        let started = Instant::now();
        let raw = self
            .plugins
            .invoke_payment_provider(provider_key(&payment.provider), operation, &input)
            .await;
        let elapsed = started.elapsed().as_millis() as i32;
        let record_timing = lines >= 2 || qty >= 2;
        if record_timing {
            tracing::info!(
                wasm_provider_ms = elapsed,
                cart_id = ?cart_id,
                line_count = lines,
                "wasm provider overhead"
            );
        }
        let (status, unknown, reference) = match raw {
            Ok(body) => {
                let parsed: serde_json::Value =
                    serde_json::from_str(&body).unwrap_or(serde_json::json!({}));
                match parsed["outcome"].as_str() {
                    Some("succeeded") if operation == "authorize" => (
                        "pending",
                        false,
                        parsed["reference"].as_str().map(str::to_string),
                    ),
                    Some("succeeded") => (
                        "completed",
                        false,
                        parsed["reference"].as_str().map(str::to_string),
                    ),
                    Some("unknown") => ("processing", true, None),
                    _ => ("failed", false, None),
                }
            }
            Err(_) => ("processing", true, None),
        };
        let tx = self.db.begin(ctx).await.map_err(internal)?;
        let timing = if record_timing { Some(elapsed) } else { None };
        let update = match tx.dialect() {
            Dialect::Postgres => {
                "UPDATE payments SET status = $1, outcome_unknown = $2, wasm_provider_ms = COALESCE($3, wasm_provider_ms), updated_at = now() \
                 WHERE store_id = $4::uuid AND id = $5::uuid"
            }
            Dialect::Sqlite => {
                "UPDATE payments SET status = ?, outcome_unknown = ?, wasm_provider_ms = COALESCE(?, wasm_provider_ms), updated_at = datetime('now') \
                 WHERE store_id = ? AND id = ?"
            }
        };
        let unknown_bind: sea_orm::Value = match tx.dialect() {
            Dialect::Postgres => unknown.into(),
            Dialect::Sqlite => (if unknown { 1 } else { 0 }).into(),
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                update,
                [
                    status.into(),
                    unknown_bind,
                    timing.into(),
                    uuid_val(tx.dialect(), tx.store_id()),
                    uuid_val(tx.dialect(), payment.id),
                ],
            ))
            .await
            .map_err(db_err)?;
        let _ = reference;
        tx.commit().await.map_err(internal)?;
        Ok(PaymentOutcome {
            status: status.into(),
            outcome_unknown: unknown,
        })
    }
}

#[async_trait::async_trait]
impl PaymentPort for Payments {
    async fn process(
        &self,
        ctx: &TenantContext,
        owner: Uuid,
    ) -> Result<PaymentOutcome, WorkflowError> {
        self.process_owner(ctx, owner).await
    }

    async fn available_methods(
        &self,
        _tenant: &TenantContext,
        _purchase: &PurchaseView,
    ) -> Result<Vec<MethodOffer>, WorkflowError> {
        Ok(vec![MethodOffer {
            method: "offline".into(),
        }])
    }

    async fn sync_owner(&self, tx: &mut Tx, owner: Uuid) -> Result<(), WorkflowError> {
        sync_owner(tx, owner).await
    }

    async fn requirements(&self, tx: &Tx, owner: Uuid) -> Result<Vec<Requirement>, WorkflowError> {
        let payments = load_owner_payments(tx, owner).await?;
        if payments.iter().any(|row| row.status != "void") {
            Ok(Vec::new())
        } else {
            Ok(vec![Requirement {
                code: "payment_required".into(),
            }])
        }
    }
}
