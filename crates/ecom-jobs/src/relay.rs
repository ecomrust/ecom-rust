use ecom_db::{DbError, Dialect, Pool};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};

pub async fn claim_pending(pool: &Pool, worker: &str, limit: i32) -> Result<i32, DbError> {
    match pool.dialect() {
        Dialect::Postgres => {
            let row = pool
                .conn()
                .query_one_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "SELECT claim_outbox($1, $2) AS n",
                    [worker.to_string().into(), limit.into()],
                ))
                .await
                .map_err(|e| DbError(e.to_string()))?
                .ok_or_else(|| DbError("claim_outbox returned no row".into()))?;
            row.try_get("", "n").map_err(|e| DbError(e.to_string()))
        }
        Dialect::Sqlite => {
            pool.conn()
                .execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Sqlite,
                    "UPDATE outbox_events SET status = 'dispatched', claimed_by = ?, \
                     dispatched_at = datetime('now') \
                     WHERE id IN (SELECT id FROM outbox_events WHERE status = 'pending' LIMIT ?)",
                    [worker.to_string().into(), limit.into()],
                ))
                .await
                .map_err(|e| DbError(e.to_string()))?;
            Ok(limit)
        }
    }
}

/// Claim pending rows and mark them dispatched. Foundation drain is in-process.
pub async fn relay_once(pool: &Pool, worker: &str) -> Result<i32, DbError> {
    claim_pending(pool, worker, 200).await
}
