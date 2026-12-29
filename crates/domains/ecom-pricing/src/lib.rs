//! Thin base prices in the store currency.

mod sql;

use std::collections::HashMap;
use std::str::FromStr;

use ecom_db::{DbDecimal, Dialect};
use ecom_kernel::ports::dto::{BasePrice, PriceQuote, PriceRequest, WorkflowError};
use ecom_kernel::ports::PricingPort;
use ecom_kernel::{TenantContext, Tx};
use rust_decimal::Decimal;
use sea_orm::{ConnectionTrait, Statement};
use uuid::Uuid;

use sql::{backend, parse_uuid, uuid_val};

pub fn name() -> &'static str {
    "ecom-pricing"
}

#[derive(Clone, Copy, Default)]
pub struct Pricing;

fn db_err(err: sea_orm::DbErr) -> WorkflowError {
    WorkflowError::new("internal_error", err.to_string())
}

fn parse_amount(raw: &str) -> Result<Decimal, WorkflowError> {
    let amount = Decimal::from_str(raw.trim())
        .map_err(|_| WorkflowError::new("validation_error", "price amount is invalid"))?;
    if amount.is_sign_negative() {
        return Err(WorkflowError::new(
            "validation_error",
            "price amount must be zero or greater",
        ));
    }
    DbDecimal::<4>::new(amount)
        .map_err(|_| WorkflowError::new("validation_error", "price amount has too many decimals"))?;
    Ok(amount)
}

fn amount_bind(dialect: Dialect, amount: Decimal) -> Result<sea_orm::Value, WorkflowError> {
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

fn amount_text(dialect: Dialect, row: &sea_orm::QueryResult) -> Result<String, WorkflowError> {
    match dialect {
        Dialect::Postgres => {
            let raw: String = row
                .try_get("", "amount")
                .or_else(|_| {
                    row.try_get::<Decimal>("", "amount")
                        .map(|d| d.normalize().to_string())
                })
                .map_err(db_err)?;
            Ok(trim_amount(&raw))
        }
        Dialect::Sqlite => {
            let stored: i64 = row.try_get("", "amount").map_err(db_err)?;
            Ok(trim_amount(
                &DbDecimal::<4>::from_sqlite_integer(stored).0.normalize().to_string(),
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

async fn store_currency(tx: &Tx) -> Result<String, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT currency FROM markets WHERE store_id = $1::uuid AND is_default AND deleted_at IS NULL"
        }
        Dialect::Sqlite => {
            "SELECT currency FROM markets WHERE store_id = ? AND is_default = 1 AND deleted_at IS NULL"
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
        .ok_or_else(|| WorkflowError::new("not_found", "default market was not found"))?;
    row.try_get("", "currency").map_err(db_err)
}

#[async_trait::async_trait]
impl PricingPort for Pricing {
    async fn prices(
        &self,
        tenant: &TenantContext,
        _req: &PriceRequest,
    ) -> Result<Vec<PriceQuote>, WorkflowError> {
        let _ = tenant;
        Err(WorkflowError::new(
            "port_unimplemented",
            "browse price quotes land with checkout",
        ))
    }

    async fn base_prices(
        &self,
        tx: &Tx,
        variants: &[Uuid],
    ) -> Result<HashMap<Uuid, Vec<BasePrice>>, WorkflowError> {
        let mut out: HashMap<Uuid, Vec<BasePrice>> =
            variants.iter().map(|id| (*id, Vec::new())).collect();
        let dialect = tx.dialect();
        let param = |n: usize| match dialect {
            Dialect::Postgres => format!("${n}::uuid"),
            Dialect::Sqlite => format!("?{n}"),
        };
        let amount = match dialect {
            Dialect::Postgres => "amount::text AS amount",
            Dialect::Sqlite => "amount",
        };
        for chunk in variants.chunks(500) {
            let list = (2..chunk.len() + 2).map(param).collect::<Vec<_>>().join(", ");
            let sql = format!(
                "SELECT variant_id, currency, {amount} FROM prices \
                 WHERE store_id = {} AND variant_id IN ({list}) \
                 AND price_list_id IS NULL AND deleted_at IS NULL",
                param(1)
            );
            let values: Vec<sea_orm::Value> = std::iter::once(tx.store_id())
                .chain(chunk.iter().copied())
                .map(|id| uuid_val(dialect, id))
                .collect();
            let rows = tx
                .conn()
                .query_all_raw(Statement::from_sql_and_values(backend(dialect), sql, values))
                .await
                .map_err(db_err)?;
            for row in rows {
                let id = parse_uuid(dialect, &row, "variant_id")
                    .map_err(|e| WorkflowError::new("internal_error", e))?;
                let currency: String = row.try_get("", "currency").map_err(db_err)?;
                out.entry(id).or_default().push(BasePrice {
                    currency,
                    amount: amount_text(dialect, &row)?,
                });
            }
        }
        Ok(out)
    }

    async fn replace_base_prices(
        &self,
        tx: &mut Tx,
        variant: Uuid,
        prices: &[BasePrice],
    ) -> Result<(), WorkflowError> {
        let currency = store_currency(tx).await?;
        let clear = match tx.dialect() {
            Dialect::Postgres => {
                "UPDATE prices SET deleted_at = now(), updated_at = now() \
                 WHERE store_id = $1::uuid AND variant_id = $2::uuid \
                 AND price_list_id IS NULL AND deleted_at IS NULL"
            }
            Dialect::Sqlite => {
                "UPDATE prices SET deleted_at = datetime('now'), updated_at = datetime('now') \
                 WHERE store_id = ? AND variant_id = ? \
                 AND price_list_id IS NULL AND deleted_at IS NULL"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                clear,
                [
                    uuid_val(tx.dialect(), tx.store_id()),
                    uuid_val(tx.dialect(), variant),
                ],
            ))
            .await
            .map_err(db_err)?;
        for price in prices {
            if price.currency != currency {
                return Err(WorkflowError::new(
                    "validation_error",
                    "base price currency must match the store currency",
                ));
            }
            let amount = parse_amount(&price.amount)?;
            let id = Uuid::now_v7();
            let sql = match tx.dialect() {
                Dialect::Postgres => {
                    "INSERT INTO prices (id, store_id, variant_id, currency, amount, min_quantity, created_at, updated_at) \
                     VALUES ($1::uuid, $2::uuid, $3::uuid, $4, $5::numeric, 1, now(), now())"
                }
                Dialect::Sqlite => {
                    "INSERT INTO prices (id, store_id, variant_id, currency, amount, min_quantity, created_at, updated_at) \
                     VALUES (?, ?, ?, ?, ?, 1, datetime('now'), datetime('now'))"
                }
            };
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    backend(tx.dialect()),
                    sql,
                    [
                        uuid_val(tx.dialect(), id),
                        uuid_val(tx.dialect(), tx.store_id()),
                        uuid_val(tx.dialect(), variant),
                        price.currency.clone().into(),
                        amount_bind(tx.dialect(), amount)?,
                    ],
                ))
                .await
                .map_err(db_err)?;
        }
        Ok(())
    }
}

