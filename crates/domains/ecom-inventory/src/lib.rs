//! Default stock location and first-slice stock counts. The movement ledger waits.

mod sql;

use ecom_db::Dialect;
use ecom_kernel::ports::dto::{LevelUpsert, StockAnswer, StockLine, StockQuery, WorkflowError};
use ecom_kernel::ports::InventoryPort;
use ecom_kernel::{Db, TenantContext, Tx};
use sea_orm::{ConnectionTrait, Statement};
use uuid::Uuid;

use sql::{backend, parse_uuid, uuid_val};

pub fn name() -> &'static str {
    "ecom-inventory"
}

#[derive(Clone)]
pub struct Inventory {
    db: Db,
}

impl Inventory {
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

fn db_err(err: sea_orm::DbErr) -> WorkflowError {
    WorkflowError::new("internal_error", err.to_string())
}

pub async fn ensure_default_location(tx: &mut Tx) -> Result<Uuid, WorkflowError> {
    let find = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM stock_locations WHERE store_id = $1::uuid AND is_default \
             AND seller_id IS NULL AND deleted_at IS NULL"
        }
        Dialect::Sqlite => {
            "SELECT id FROM stock_locations WHERE store_id = ? AND is_default = 1 \
             AND seller_id IS NULL AND deleted_at IS NULL"
        }
    };
    if let Some(row) = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            find,
            [uuid_val(tx.dialect(), tx.store_id())],
        ))
        .await
        .map_err(db_err)?
    {
        return parse_uuid(tx.dialect(), &row, "id")
            .map_err(|e| WorkflowError::new("internal_error", e));
    }

    let name = store_name(tx).await?;
    let id = Uuid::now_v7();
    let insert = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO stock_locations (id, store_id, name, kind, is_default, active, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3, 'warehouse', TRUE, TRUE, now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO stock_locations (id, store_id, name, kind, is_default, active, created_at, updated_at) \
             VALUES (?, ?, ?, 'warehouse', 1, 1, datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            insert,
            [
                uuid_val(tx.dialect(), id),
                uuid_val(tx.dialect(), tx.store_id()),
                name.into(),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(id)
}

async fn store_name(tx: &Tx) -> Result<String, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => "SELECT name FROM stores WHERE id = $1::uuid",
        Dialect::Sqlite => "SELECT name FROM stores WHERE id = ?",
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [uuid_val(tx.dialect(), tx.store_id())],
        ))
        .await
        .map_err(db_err)?;
    Ok(row
        .and_then(|row| row.try_get::<String>("", "name").ok())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "Default".into()))
}

pub async fn upsert_levels(tx: &mut Tx, rows: &[LevelUpsert]) -> Result<u32, WorkflowError> {
    let mut changed = 0;
    for row in rows {
        if row.count_on_hand < 0 {
            return Err(WorkflowError::new(
                "validation_error",
                "count_on_hand cannot be negative",
            ));
        }
        let find = match tx.dialect() {
            Dialect::Postgres => {
                "SELECT id FROM stock_levels WHERE store_id = $1::uuid AND variant_id = $2::uuid \
                 AND stock_location_id = $3::uuid AND deleted_at IS NULL"
            }
            Dialect::Sqlite => {
                "SELECT id FROM stock_levels WHERE store_id = ? AND variant_id = ? \
                 AND stock_location_id = ? AND deleted_at IS NULL"
            }
        };
        let existing = tx
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                find,
                [
                    uuid_val(tx.dialect(), tx.store_id()),
                    uuid_val(tx.dialect(), row.variant_id),
                    uuid_val(tx.dialect(), row.location_id),
                ],
            ))
            .await
            .map_err(db_err)?;
        if existing.is_some() {
            let sql = match tx.dialect() {
                Dialect::Postgres => {
                    "UPDATE stock_levels SET count_on_hand = $1, updated_at = now() \
                     WHERE store_id = $2::uuid AND variant_id = $3::uuid \
                     AND stock_location_id = $4::uuid AND deleted_at IS NULL"
                }
                Dialect::Sqlite => {
                    "UPDATE stock_levels SET count_on_hand = ?, updated_at = datetime('now') \
                     WHERE store_id = ? AND variant_id = ? AND stock_location_id = ? AND deleted_at IS NULL"
                }
            };
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    backend(tx.dialect()),
                    sql,
                    [
                        row.count_on_hand.into(),
                        uuid_val(tx.dialect(), tx.store_id()),
                        uuid_val(tx.dialect(), row.variant_id),
                        uuid_val(tx.dialect(), row.location_id),
                    ],
                ))
                .await
                .map_err(db_err)?;
        } else {
            let id = Uuid::now_v7();
            let sql = match tx.dialect() {
                Dialect::Postgres => {
                    "INSERT INTO stock_levels (id, store_id, stock_location_id, variant_id, count_on_hand, \
                     allocated_count, reserved_count, incoming_count, backorderable, metadata, created_at, updated_at) \
                     VALUES ($1::uuid, $2::uuid, $3::uuid, $4::uuid, $5, 0, 0, 0, FALSE, '{}'::jsonb, now(), now())"
                }
                Dialect::Sqlite => {
                    "INSERT INTO stock_levels (id, store_id, stock_location_id, variant_id, count_on_hand, \
                     allocated_count, reserved_count, incoming_count, backorderable, metadata, created_at, updated_at) \
                     VALUES (?, ?, ?, ?, ?, 0, 0, 0, 0, '{}', datetime('now'), datetime('now'))"
                }
            };
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    backend(tx.dialect()),
                    sql,
                    [
                        uuid_val(tx.dialect(), id),
                        uuid_val(tx.dialect(), tx.store_id()),
                        uuid_val(tx.dialect(), row.location_id),
                        uuid_val(tx.dialect(), row.variant_id),
                        row.count_on_hand.into(),
                    ],
                ))
                .await
                .map_err(db_err)?;
        }
        changed += 1;
    }
    Ok(changed)
}

async fn available_count(tx: &Tx, variant: Uuid) -> Result<i32, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT COALESCE(SUM(count_on_hand - allocated_count - reserved_count), 0)::bigint AS available \
             FROM stock_levels WHERE store_id = $1::uuid AND variant_id = $2::uuid AND deleted_at IS NULL"
        }
        Dialect::Sqlite => {
            "SELECT COALESCE(SUM(count_on_hand - allocated_count - reserved_count), 0) AS available \
             FROM stock_levels WHERE store_id = ? AND variant_id = ? AND deleted_at IS NULL"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), variant),
            ],
        ))
        .await
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("internal_error", "stock sum missing"))?;
    let available: i64 = row.try_get("", "available").map_err(db_err)?;
    Ok(available.max(0) as i32)
}

#[async_trait::async_trait]
impl InventoryPort for Inventory {
    async fn availability(
        &self,
        tenant: &TenantContext,
        items: &[StockQuery],
    ) -> Result<Vec<StockAnswer>, WorkflowError> {
        let tx = self
            .db
            .begin_read(tenant)
            .await
            .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
        let mut out = Vec::new();
        for item in items {
            out.push(StockAnswer {
                variant_id: item.variant_id,
                available: available_count(&tx, item.variant_id).await?,
            });
        }
        tx.rollback()
            .await
            .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
        Ok(out)
    }

    async fn reserve(
        &self,
        _tx: &mut Tx,
        _owner: Uuid,
        _items: &[StockLine],
    ) -> Result<(), WorkflowError> {
        Err(WorkflowError::unimplemented("InventoryPort::reserve"))
    }

    async fn release(&self, _tx: &mut Tx, _owner: Uuid) -> Result<(), WorkflowError> {
        Err(WorkflowError::unimplemented("InventoryPort::release"))
    }

    async fn allocate(
        &self,
        _tx: &mut Tx,
        _order: Uuid,
        _items: &[StockLine],
    ) -> Result<(), WorkflowError> {
        Err(WorkflowError::unimplemented("InventoryPort::allocate"))
    }

    async fn ensure_default_location(&self, tx: &mut Tx) -> Result<Uuid, WorkflowError> {
        ensure_default_location(tx).await
    }

    async fn upsert_levels(
        &self,
        tx: &mut Tx,
        rows: &[LevelUpsert],
    ) -> Result<u32, WorkflowError> {
        upsert_levels(tx, rows).await
    }
}
