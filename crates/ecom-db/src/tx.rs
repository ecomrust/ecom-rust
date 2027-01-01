use crate::dialect::Dialect;
use crate::guard::{assert_tenant_sql, development_guard_enabled};
use crate::pool::{DbError, Pool};
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseTransaction, Statement, TransactionTrait};
use uuid::Uuid;

pub const DEFAULT_LOCK_TIMEOUT: &str = "5s";
pub const DEFAULT_STATEMENT_TIMEOUT: &str = "15s";

pub struct DbTx {
    inner: DatabaseTransaction,
    dialect: Dialect,
}

impl DbTx {
    pub fn dialect(&self) -> Dialect {
        self.dialect
    }

    pub fn conn(&self) -> &DatabaseTransaction {
        &self.inner
    }

    pub async fn commit(self) -> Result<(), DbError> {
        self.inner
            .commit()
            .await
            .map_err(|e| DbError(e.to_string()))
    }

    pub async fn rollback(self) -> Result<(), DbError> {
        self.inner
            .rollback()
            .await
            .map_err(|e| DbError(e.to_string()))
    }

    pub async fn into_tenant(self, store_id: Uuid, actor: &str) -> Result<Self, DbError> {
        apply_tenant_locals(&self.inner, self.dialect, store_id, actor).await?;
        Ok(self)
    }
}

impl Pool {
    pub async fn begin_global(&self) -> Result<DbTx, DbError> {
        let inner = self
            .conn()
            .begin()
            .await
            .map_err(|e| DbError(e.to_string()))?;
        if self.dialect() == Dialect::Postgres {
            inner
                .execute_unprepared(&format!(
                    "SET LOCAL lock_timeout = '{DEFAULT_LOCK_TIMEOUT}'"
                ))
                .await
                .map_err(|e| DbError(e.to_string()))?;
            inner
                .execute_unprepared(&format!(
                    "SET LOCAL statement_timeout = '{DEFAULT_STATEMENT_TIMEOUT}'"
                ))
                .await
                .map_err(|e| DbError(e.to_string()))?;
        }
        Ok(DbTx {
            inner,
            dialect: self.dialect(),
        })
    }

    pub async fn begin_tenant(
        &self,
        store_id: Uuid,
        actor: &str,
        read_only: bool,
    ) -> Result<DbTx, DbError> {
        let inner = self
            .conn()
            .begin()
            .await
            .map_err(|e| DbError(e.to_string()))?;
        if read_only && self.dialect() == Dialect::Postgres {
            inner
                .execute_unprepared("SET TRANSACTION READ ONLY")
                .await
                .map_err(|e| DbError(e.to_string()))?;
        }
        apply_tenant_locals(&inner, self.dialect(), store_id, actor).await?;
        Ok(DbTx {
            inner,
            dialect: self.dialect(),
        })
    }
}

async fn apply_tenant_locals(
    txn: &DatabaseTransaction,
    dialect: Dialect,
    store_id: Uuid,
    actor: &str,
) -> Result<(), DbError> {
    match dialect {
        Dialect::Postgres => {
            txn.execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "SELECT set_config('app.store_id', $1, true), set_config('app.actor', $2, true)",
                [store_id.to_string().into(), actor.to_string().into()],
            ))
            .await
            .map_err(|e| DbError(e.to_string()))?;
            txn.execute_unprepared(&format!(
                "SET LOCAL lock_timeout = '{DEFAULT_LOCK_TIMEOUT}'"
            ))
            .await
            .map_err(|e| DbError(e.to_string()))?;
            txn.execute_unprepared(&format!(
                "SET LOCAL statement_timeout = '{DEFAULT_STATEMENT_TIMEOUT}'"
            ))
            .await
            .map_err(|e| DbError(e.to_string()))?;
        }
        Dialect::Sqlite => {
            // SQLite has no GUC/RLS. Tenant filters stay on the repository queries.
            let _ = (store_id, actor);
        }
    }
    Ok(())
}

/// Query tenant tables on a pooled connection that is not inside `Tx`.
/// PostgreSQL RLS returns no rows when `app.store_id` is unset. Development
/// also refuses SQL that does not mention `store_id`.
pub async fn query_outside_tx<C: ConnectionTrait>(
    conn: &C,
    dialect: Dialect,
    sql: &str,
) -> Result<(), DbError> {
    if development_guard_enabled() {
        assert_tenant_sql(sql).map_err(DbError)?;
    }
    let backend = match dialect {
        Dialect::Postgres => DatabaseBackend::Postgres,
        Dialect::Sqlite => DatabaseBackend::Sqlite,
    };
    let _ = conn
        .query_all_raw(Statement::from_string(backend, sql.to_string()))
        .await
        .map_err(|e| DbError(e.to_string()))?;
    Ok(())
}
