use std::future::Future;

use crate::context::TenantContext;
use ecom_db::Pool;
use ecom_db::pool::DbError;
use ecom_db::tx::DbTx;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use uuid::Uuid;

struct HeldTx(*const Tx);

// The pointer is only dereferenced while `with_held_tx` is awaiting the caller
// future, and that future cannot outlive the borrowed transaction.
unsafe impl Send for HeldTx {}
unsafe impl Sync for HeldTx {}

tokio::task_local! {
    static HELD_TX: HeldTx;
}

/// Runs `fut` with `tx` available to readers that must stay on this connection.
pub async fn with_held_tx<F, T>(tx: &Tx, fut: F) -> T
where
    F: Future<Output = T>,
{
    HELD_TX.scope(HeldTx(tx as *const Tx), fut).await
}

/// True when this task already published the transaction it is holding.
pub fn sqlite_tx_held() -> bool {
    HELD_TX.try_with(|_| ()).is_ok()
}

/// The transaction this task published, valid only while `with_held_tx` is running.
pub fn current_held_tx() -> Option<&'static Tx> {
    let ptr = HELD_TX.try_with(|held| held.0).ok()?;
    // SAFETY: `with_held_tx` keeps `tx` alive until the scoped future finishes.
    Some(unsafe { &*ptr })
}

#[derive(Clone)]
pub struct Db {
    pool: Pool,
}

impl Db {
    pub fn new(pool: Pool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &Pool {
        &self.pool
    }

    pub async fn begin(&self, ctx: &TenantContext) -> Result<Tx, DbError> {
        let inner = self
            .pool
            .begin_tenant(ctx.store_id(), ctx.actor(), false)
            .await?;
        Ok(Tx {
            inner,
            ctx: ctx.clone(),
            read_only: false,
            emitted: false,
            shared_promotions: None,
        })
    }

    pub async fn begin_read(&self, ctx: &TenantContext) -> Result<Tx, DbError> {
        let inner = self
            .pool
            .begin_tenant(ctx.store_id(), ctx.actor(), true)
            .await?;
        Ok(Tx {
            inner,
            ctx: ctx.clone(),
            read_only: true,
            emitted: false,
            shared_promotions: None,
        })
    }

    pub async fn begin_global(&self) -> Result<GlobalTx, DbError> {
        let inner = self.pool.begin_global().await?;
        Ok(GlobalTx {
            inner,
            emitted: false,
        })
    }
}

pub struct GlobalTx {
    inner: DbTx,
    emitted: bool,
}

impl GlobalTx {
    pub fn dialect(&self) -> ecom_db::Dialect {
        self.inner.dialect()
    }

    pub fn conn(&self) -> &impl ConnectionTrait {
        self.inner.conn()
    }

    pub async fn into_tenant(self, ctx: &TenantContext) -> Result<Tx, DbError> {
        let inner = self.inner.into_tenant(ctx.store_id(), ctx.actor()).await?;
        Ok(Tx {
            inner,
            ctx: ctx.clone(),
            read_only: false,
            emitted: self.emitted,
            shared_promotions: None,
        })
    }

    pub async fn commit(self) -> Result<(), DbError> {
        if self.emitted && self.inner.dialect() == ecom_db::Dialect::Postgres {
            self.inner
                .conn()
                .execute_unprepared("NOTIFY ecom_outbox")
                .await
                .map_err(|e| DbError(e.to_string()))?;
        }
        self.inner.commit().await
    }

    pub async fn rollback(self) -> Result<(), DbError> {
        self.inner.rollback().await
    }

    pub async fn emit(&mut self, name: &str, payload: &str) -> Result<Uuid, DbError> {
        let id = Uuid::now_v7();
        let actor = "{\"kind\":\"system\",\"source\":\"identity\"}";
        match self.inner.dialect() {
            ecom_db::Dialect::Postgres => {
                self.inner
                    .conn()
                    .execute_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Postgres,
                        "INSERT INTO system_outbox_events \
                         (id, kind, name, version, payload, actor, context, status, attempts, available_at) \
                         VALUES ($1::uuid, 'event', $2, 1, $3::jsonb, $4::jsonb, '{}'::jsonb, 'pending', 0, now())",
                        [
                            id.to_string().into(),
                            name.to_string().into(),
                            payload.to_string().into(),
                            actor.into(),
                        ],
                    ))
                    .await
                    .map_err(|e| DbError(e.to_string()))?;
            }
            ecom_db::Dialect::Sqlite => {
                self.inner
                    .conn()
                    .execute_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Sqlite,
                        "INSERT INTO system_outbox_events \
                         (id, kind, name, version, payload, actor, context, status, attempts, available_at) \
                         VALUES (?, 'event', ?, 1, ?, ?, '{}', 'pending', 0, datetime('now'))",
                        [
                            id.as_bytes().to_vec().into(),
                            name.to_string().into(),
                            payload.to_string().into(),
                            actor.into(),
                        ],
                    ))
                    .await
                    .map_err(|e| DbError(e.to_string()))?;
            }
        }
        self.emitted = true;
        Ok(id)
    }
}

pub struct Tx {
    inner: DbTx,
    ctx: TenantContext,
    read_only: bool,
    emitted: bool,
    shared_promotions: Option<(Uuid, Vec<Uuid>)>,
}

impl Tx {
    pub fn ctx(&self) -> &TenantContext {
        &self.ctx
    }

    pub fn store_id(&self) -> Uuid {
        self.ctx.store_id()
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub fn dialect(&self) -> ecom_db::Dialect {
        self.inner.dialect()
    }

    pub fn conn(&self) -> &impl ConnectionTrait {
        self.inner.conn()
    }

    /// The promotions this transaction already share-locked for `owner`.
    pub fn shared_promotions(&self, owner: Uuid) -> Option<&[Uuid]> {
        match &self.shared_promotions {
            Some((held, ids)) if *held == owner => Some(ids),
            _ => None,
        }
    }

    pub fn hold_shared_promotions(&mut self, owner: Uuid, ids: Vec<Uuid>) {
        self.shared_promotions = Some((owner, ids));
    }

    pub async fn commit(self) -> Result<(), DbError> {
        if self.emitted && self.inner.dialect() == ecom_db::Dialect::Postgres {
            self.inner
                .conn()
                .execute_unprepared("NOTIFY ecom_outbox")
                .await
                .map_err(|e| DbError(e.to_string()))?;
        }
        self.inner.commit().await
    }

    pub async fn rollback(self) -> Result<(), DbError> {
        self.inner.rollback().await
    }

    /// Insert an outbox event in the caller transaction.
    pub async fn emit(&mut self, name: &str, payload: &str) -> Result<Uuid, DbError> {
        self.insert_outbox("event", name, payload).await
    }

    /// Insert a job in the caller transaction; it runs only once that transaction commits.
    pub async fn enqueue(&mut self, name: &str, payload: &str) -> Result<Uuid, DbError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(DbError("job name is required".into()));
        }
        self.insert_outbox("job", name, payload).await
    }

    async fn insert_outbox(
        &mut self,
        kind: &str,
        name: &str,
        payload: &str,
    ) -> Result<Uuid, DbError> {
        if self.read_only {
            return Err(DbError("cannot emit on a read-only transaction".into()));
        }
        let id = Uuid::now_v7();
        let store_id = self.store_id();
        let actor = format!(
            "{{\"kind\":\"system\",\"source\":\"{}\"}}",
            self.ctx.actor().replace('"', "")
        );
        match self.inner.dialect() {
            ecom_db::Dialect::Postgres => {
                self.inner
                    .conn()
                    .execute_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Postgres,
                        "INSERT INTO outbox_events \
                         (id, store_id, kind, name, version, payload, actor, context, status, attempts, available_at) \
                         VALUES ($1::uuid, $2::uuid, $6, $3, 1, $4::jsonb, $5::jsonb, '{}'::jsonb, 'pending', 0, now())",
                        [
                            id.to_string().into(),
                            store_id.to_string().into(),
                            name.to_string().into(),
                            payload.to_string().into(),
                            actor.into(),
                            kind.to_string().into(),
                        ],
                    ))
                    .await
                    .map_err(|e| DbError(e.to_string()))?;
            }
            ecom_db::Dialect::Sqlite => {
                self.inner
                    .conn()
                    .execute_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Sqlite,
                        "INSERT INTO outbox_events \
                         (id, store_id, kind, name, version, payload, actor, context, status, attempts, available_at) \
                         VALUES (?, ?, ?, ?, 1, ?, ?, '{}', 'pending', 0, datetime('now'))",
                        [
                            id.as_bytes().to_vec().into(),
                            store_id.as_bytes().to_vec().into(),
                            kind.to_string().into(),
                            name.to_string().into(),
                            payload.to_string().into(),
                            actor.into(),
                        ],
                    ))
                    .await
                    .map_err(|e| DbError(e.to_string()))?;
            }
        }
        self.emitted = true;
        Ok(id)
    }

    /// Next prefixed document number for this store and sequence key.
    pub async fn next_number(&mut self, key: &str, prefix: &str) -> Result<String, DbError> {
        if self.read_only {
            return Err(DbError("cannot number on a read-only transaction".into()));
        }
        if key.is_empty() {
            return Err(DbError("number key is required".into()));
        }
        // Existing order numbers start at 1001; later keys start at 1.
        let start: i64 = if key == "order" { 1001 } else { 1 };
        let store_id = self.store_id();
        let id = Uuid::now_v7();
        let row = match self.inner.dialect() {
            ecom_db::Dialect::Postgres => self
                .inner
                .conn()
                .query_one_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "INSERT INTO number_sequences (id, store_id, key, scope, period, value, created_at, updated_at) \
                     VALUES ($1::uuid, $2::uuid, $3, '', '', $4, now(), now()) \
                     ON CONFLICT (store_id, key, scope, period) \
                     DO UPDATE SET value = number_sequences.value + 1, updated_at = now() RETURNING value",
                    [
                        id.to_string().into(),
                        store_id.to_string().into(),
                        key.to_string().into(),
                        start.into(),
                    ],
                ))
                .await
                .map_err(|e| DbError(e.to_string()))?,
            ecom_db::Dialect::Sqlite => self
                .inner
                .conn()
                .query_one_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Sqlite,
                    "INSERT INTO number_sequences (id, store_id, key, scope, period, value, created_at, updated_at) \
                     VALUES (?, ?, ?, '', '', ?, datetime('now'), datetime('now')) \
                     ON CONFLICT (store_id, key, scope, period) \
                     DO UPDATE SET value = number_sequences.value + 1, updated_at = datetime('now') RETURNING value",
                    [
                        id.as_bytes().to_vec().into(),
                        store_id.as_bytes().to_vec().into(),
                        key.to_string().into(),
                        start.into(),
                    ],
                ))
                .await
                .map_err(|e| DbError(e.to_string()))?,
        }
        .ok_or_else(|| DbError("number missing".into()))?;
        let value: i64 = row
            .try_get("", "value")
            .map_err(|e| DbError(e.to_string()))?;
        Ok(format!("{prefix}{value}"))
    }

    /// Count channels for this tenant. Always filters `store_id` even with RLS.
    pub async fn count_channels(&self) -> Result<i64, DbError> {
        let store_id = self.store_id();
        match self.inner.dialect() {
            ecom_db::Dialect::Postgres => {
                let row = self
                    .inner
                    .conn()
                    .query_one_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Postgres,
                        "SELECT count(*)::bigint AS n FROM channels WHERE store_id = $1::uuid",
                        [store_id.to_string().into()],
                    ))
                    .await
                    .map_err(|e| DbError(e.to_string()))?
                    .ok_or_else(|| DbError("count channels returned no row".into()))?;
                row.try_get("", "n").map_err(|e| DbError(e.to_string()))
            }
            ecom_db::Dialect::Sqlite => {
                let row = self
                    .inner
                    .conn()
                    .query_one_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Sqlite,
                        "SELECT count(*) AS n FROM channels WHERE store_id = ?",
                        [store_id.as_bytes().to_vec().into()],
                    ))
                    .await
                    .map_err(|e| DbError(e.to_string()))?
                    .ok_or_else(|| DbError("count channels returned no row".into()))?;
                row.try_get("", "n").map_err(|e| DbError(e.to_string()))
            }
        }
    }

    pub async fn channel_store_ids(&self) -> Result<Vec<Uuid>, DbError> {
        let store_id = self.store_id();
        match self.inner.dialect() {
            ecom_db::Dialect::Postgres => {
                let rows = self
                    .inner
                    .conn()
                    .query_all_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Postgres,
                        "SELECT store_id::text AS store_id FROM channels WHERE store_id = $1::uuid",
                        [store_id.to_string().into()],
                    ))
                    .await
                    .map_err(|e| DbError(e.to_string()))?;
                let mut ids = Vec::new();
                for row in rows {
                    let raw: String = row
                        .try_get("", "store_id")
                        .map_err(|e| DbError(e.to_string()))?;
                    ids.push(Uuid::parse_str(&raw).map_err(|e| DbError(e.to_string()))?);
                }
                Ok(ids)
            }
            ecom_db::Dialect::Sqlite => {
                let rows = self
                    .inner
                    .conn()
                    .query_all_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Sqlite,
                        "SELECT store_id FROM channels WHERE store_id = ?",
                        [store_id.as_bytes().to_vec().into()],
                    ))
                    .await
                    .map_err(|e| DbError(e.to_string()))?;
                let mut ids = Vec::new();
                for row in rows {
                    let raw: Vec<u8> = row
                        .try_get("", "store_id")
                        .map_err(|e| DbError(e.to_string()))?;
                    ids.push(Uuid::from_slice(&raw).map_err(|e| DbError(e.to_string()))?);
                }
                Ok(ids)
            }
        }
    }
}
