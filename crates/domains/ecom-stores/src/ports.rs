use std::collections::HashSet;
use std::sync::Arc;

use ecom_db::Dialect;
use ecom_kernel::Tx;
use ecom_kernel::ports::dto::{ChannelInfo, MarketInfo, Publishable, StoreSnapshot, WorkflowError};
use ecom_kernel::ports::{PublicationPort, StorePort};
use sea_orm::{ConnectionTrait, Statement};
use uuid::Uuid;

use crate::sql::{backend, parse_uuid, uuid_val};

#[derive(Clone, Copy, Default)]
pub struct Stores;

fn db_err(err: sea_orm::DbErr) -> WorkflowError {
    WorkflowError::new("internal_error", err.to_string())
}

fn flag(dialect: Dialect, row: &sea_orm::QueryResult, col: &str) -> Result<bool, WorkflowError> {
    match dialect {
        Dialect::Postgres => row.try_get("", col).map_err(db_err),
        Dialect::Sqlite => {
            let value: i64 = row.try_get("", col).map_err(db_err)?;
            Ok(value != 0)
        }
    }
}

#[async_trait::async_trait]
impl StorePort for Stores {
    async fn snapshot(&self, store: Uuid) -> Result<Arc<StoreSnapshot>, WorkflowError> {
        Ok(Arc::new(StoreSnapshot { store_id: store }))
    }

    async fn channels(&self, tx: &Tx) -> Result<Vec<ChannelInfo>, WorkflowError> {
        let sql = match tx.dialect() {
            Dialect::Postgres => {
                "SELECT id, name, code, active, is_default FROM channels \
                 WHERE store_id = $1::uuid AND deleted_at IS NULL"
            }
            Dialect::Sqlite => {
                "SELECT id, name, code, active, is_default FROM channels \
                 WHERE store_id = ? AND deleted_at IS NULL"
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
            out.push(ChannelInfo {
                id: parse_uuid(tx.dialect(), &row, "id")
                    .map_err(|e| WorkflowError::new("internal_error", e))?,
                name: row.try_get("", "name").map_err(db_err)?,
                code: row.try_get("", "code").map_err(db_err)?,
                active: flag(tx.dialect(), &row, "active")?,
                is_default: flag(tx.dialect(), &row, "is_default")?,
            });
        }
        Ok(out)
    }

    async fn channel(&self, tx: &Tx, id: Uuid) -> Result<ChannelInfo, WorkflowError> {
        self.channels(tx)
            .await?
            .into_iter()
            .find(|channel| channel.id == id)
            .ok_or_else(|| WorkflowError::new("not_found", "channel was not found"))
    }

    async fn markets(&self, tx: &Tx) -> Result<Vec<MarketInfo>, WorkflowError> {
        let sql = match tx.dialect() {
            Dialect::Postgres => {
                "SELECT id, name, currency, is_default, tax_inclusive, default_country_code, \
                 return_window_days FROM markets \
                 WHERE store_id = $1::uuid AND deleted_at IS NULL"
            }
            Dialect::Sqlite => {
                "SELECT id, name, currency, is_default, tax_inclusive, default_country_code, \
                 return_window_days FROM markets \
                 WHERE store_id = ? AND deleted_at IS NULL"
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
            out.push(MarketInfo {
                id: parse_uuid(tx.dialect(), &row, "id")
                    .map_err(|e| WorkflowError::new("internal_error", e))?,
                name: row.try_get("", "name").map_err(db_err)?,
                currency: row.try_get("", "currency").map_err(db_err)?,
                is_default: flag(tx.dialect(), &row, "is_default")?,
                tax_inclusive: flag(tx.dialect(), &row, "tax_inclusive")?,
                default_country_code: row.try_get("", "default_country_code").map_err(db_err)?,
                return_window_days: row.try_get("", "return_window_days").ok().flatten(),
            });
        }
        Ok(out)
    }

    async fn market(&self, tx: &Tx, id: Uuid) -> Result<MarketInfo, WorkflowError> {
        self.markets(tx)
            .await?
            .into_iter()
            .find(|market| market.id == id)
            .ok_or_else(|| WorkflowError::new("not_found", "market was not found"))
    }
}

async fn default_channel(tx: &Tx) -> Result<Uuid, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM channels WHERE store_id = $1::uuid AND is_default AND deleted_at IS NULL"
        }
        Dialect::Sqlite => {
            "SELECT id FROM channels WHERE store_id = ? AND is_default = 1 AND deleted_at IS NULL"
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
        .ok_or_else(|| WorkflowError::new("not_found", "default channel was not found"))?;
    parse_uuid(tx.dialect(), &row, "id").map_err(|e| WorkflowError::new("internal_error", e))
}

#[async_trait::async_trait]
impl PublicationPort for Stores {
    async fn published_ids(
        &self,
        tx: &Tx,
        channel: Uuid,
        kind: Publishable,
        ids: &[Uuid],
    ) -> Result<HashSet<Uuid>, WorkflowError> {
        let mut out = HashSet::new();
        let (table, column) = match kind {
            Publishable::Product => ("product_publications", "product_id"),
            Publishable::Category => ("category_publications", "category_id"),
        };
        for id in ids {
            let sql = match tx.dialect() {
                Dialect::Postgres => format!(
                    "SELECT {column} FROM {table} WHERE store_id = $1::uuid AND channel_id = $2::uuid \
                     AND {column} = $3::uuid AND (unpublished_at IS NULL OR unpublished_at > now()) \
                     AND (published_at IS NULL OR published_at <= now())"
                ),
                Dialect::Sqlite => format!(
                    "SELECT {column} FROM {table} WHERE store_id = ? AND channel_id = ? \
                     AND {column} = ? AND (unpublished_at IS NULL OR unpublished_at > datetime('now')) \
                     AND (published_at IS NULL OR published_at <= datetime('now'))"
                ),
            };
            let row = tx
                .conn()
                .query_one_raw(Statement::from_sql_and_values(
                    backend(tx.dialect()),
                    &sql,
                    [
                        uuid_val(tx.dialect(), tx.store_id()),
                        uuid_val(tx.dialect(), channel),
                        uuid_val(tx.dialect(), *id),
                    ],
                ))
                .await
                .map_err(db_err)?;
            if row.is_some() {
                out.insert(*id);
            }
        }
        Ok(out)
    }

    async fn publish_on_default_channel(
        &self,
        tx: &mut Tx,
        kind: Publishable,
        id: Uuid,
    ) -> Result<(), WorkflowError> {
        let channel = default_channel(tx).await?;
        let (table, column) = match kind {
            Publishable::Product => ("product_publications", "product_id"),
            Publishable::Category => ("category_publications", "category_id"),
        };
        let find = match tx.dialect() {
            Dialect::Postgres => format!(
                "SELECT id FROM {table} WHERE store_id = $1::uuid AND {column} = $2::uuid AND channel_id = $3::uuid"
            ),
            Dialect::Sqlite => format!(
                "SELECT id FROM {table} WHERE store_id = ? AND {column} = ? AND channel_id = ?"
            ),
        };
        let existing = tx
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                &find,
                [
                    uuid_val(tx.dialect(), tx.store_id()),
                    uuid_val(tx.dialect(), id),
                    uuid_val(tx.dialect(), channel),
                ],
            ))
            .await
            .map_err(db_err)?;
        if existing.is_some() {
            let sql = match tx.dialect() {
                Dialect::Postgres => format!(
                    "UPDATE {table} SET published_at = COALESCE(published_at, now()), unpublished_at = NULL, \
                     updated_at = now() WHERE store_id = $1::uuid AND {column} = $2::uuid AND channel_id = $3::uuid"
                ),
                Dialect::Sqlite => format!(
                    "UPDATE {table} SET published_at = COALESCE(published_at, datetime('now')), unpublished_at = NULL, \
                     updated_at = datetime('now') WHERE store_id = ? AND {column} = ? AND channel_id = ?"
                ),
            };
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    backend(tx.dialect()),
                    &sql,
                    [
                        uuid_val(tx.dialect(), tx.store_id()),
                        uuid_val(tx.dialect(), id),
                        uuid_val(tx.dialect(), channel),
                    ],
                ))
                .await
                .map_err(db_err)?;
            return Ok(());
        }
        let row_id = Uuid::now_v7();
        let sql = match tx.dialect() {
            Dialect::Postgres => format!(
                "INSERT INTO {table} (id, store_id, {column}, channel_id, published_at, announced, created_at, updated_at) \
                 VALUES ($1::uuid, $2::uuid, $3::uuid, $4::uuid, now(), FALSE, now(), now())"
            ),
            Dialect::Sqlite => format!(
                "INSERT INTO {table} (id, store_id, {column}, channel_id, published_at, announced, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, datetime('now'), 0, datetime('now'), datetime('now'))"
            ),
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                &sql,
                [
                    uuid_val(tx.dialect(), row_id),
                    uuid_val(tx.dialect(), tx.store_id()),
                    uuid_val(tx.dialect(), id),
                    uuid_val(tx.dialect(), channel),
                ],
            ))
            .await
            .map_err(db_err)?;
        Ok(())
    }
}
