use std::future::Future;

use ecom_db::{DbError, Dialect, Pool};
use uuid::Uuid;

use crate::sql::{self, id, stmt, text};

pub const RELAY_BATCH: i32 = 200;

/// One leased outbox row. Only the holder of this lease can finish it.
#[derive(Debug, Clone)]
pub struct OutboxRow {
    pub store_id: Uuid,
    pub id: Uuid,
    pub kind: String,
    pub name: String,
    pub payload: String,
    pub attempts: i32,
    lease: String,
}

/// Lease up to `limit` due rows for 60 seconds without dispatching them.
pub async fn lease_outbox(
    pool: &Pool,
    worker: &str,
    limit: i32,
) -> Result<Vec<OutboxRow>, DbError> {
    let lease = format!("{worker}:{}", Uuid::now_v7());
    let rows = sql::all(
        pool.conn(),
        stmt(
            pool.dialect(),
            "SELECT store_id, id, kind, name, payload, attempts FROM lease_outbox($1, $2)",
            "UPDATE outbox_events SET status = 'claimed', claimed_by = ?1, \
             claimed_until = datetime('now', '+60 seconds') \
             WHERE rowid IN (SELECT rowid FROM outbox_events \
               WHERE status IN ('pending', 'claimed') \
                 AND ((status = 'pending' AND available_at <= datetime('now')) \
                  OR (status = 'claimed' AND claimed_until < datetime('now'))) \
               ORDER BY id LIMIT ?2) \
             RETURNING store_id, id, kind, name, payload, attempts",
            vec![text(&lease), limit.into()],
        ),
    )
    .await?;
    let mut leased = rows
        .iter()
        .map(|row| {
            Ok(OutboxRow {
                store_id: row.try_get("", "store_id")?,
                id: row.try_get("", "id")?,
                kind: row.try_get("", "kind")?,
                name: row.try_get("", "name")?,
                payload: row.try_get("", "payload")?,
                attempts: row.try_get("", "attempts")?,
                lease: lease.clone(),
            })
        })
        .collect::<Result<Vec<_>, DbError>>()?;
    leased.sort_by_key(|row| row.id);
    Ok(leased)
}

/// Dispatch a leased row, or reschedule it after `error`.
/// Returns false when the lease was already finished or taken over.
pub async fn finish_outbox(
    pool: &Pool,
    row: &OutboxRow,
    error: Option<&str>,
) -> Result<bool, DbError> {
    finish(pool, row, error, false).await
}

/// Mark a leased row failed without another attempt.
pub(crate) async fn fail_outbox(
    pool: &Pool,
    row: &OutboxRow,
    error: &str,
) -> Result<bool, DbError> {
    finish(pool, row, Some(error), true).await
}

async fn finish(
    pool: &Pool,
    row: &OutboxRow,
    error: Option<&str>,
    fatal: bool,
) -> Result<bool, DbError> {
    let d = pool.dialect();
    let statement = stmt(
        d,
        "SELECT finish_outbox($1::uuid, $2::uuid, $3, $4::text, $5::boolean) AS finished",
        "UPDATE outbox_events SET \
           status = CASE WHEN ?4 IS NULL THEN 'dispatched' \
                         WHEN ?5 OR attempts + 1 >= 20 THEN 'failed' ELSE 'pending' END, \
           dispatched_at = CASE WHEN ?4 IS NULL THEN datetime('now') ELSE dispatched_at END, \
           attempts = CASE WHEN ?4 IS NULL THEN attempts ELSE attempts + 1 END, \
           available_at = CASE WHEN ?4 IS NULL THEN available_at \
             ELSE datetime('now', '+' || min(300, 1 << min(attempts, 9)) || ' seconds') END, \
           last_error = COALESCE(?4, last_error), \
           claimed_by = NULL, \
           claimed_until = NULL \
         WHERE store_id = ?1 AND id = ?2 AND status = 'claimed' AND claimed_by = ?3",
        vec![
            id(d, row.store_id),
            id(d, row.id),
            text(&row.lease),
            error.map(|e| e.replace('\0', "")).into(),
            fatal.into(),
        ],
    );
    match d {
        Dialect::Postgres => {
            let result = sql::one(pool.conn(), statement)
                .await?
                .ok_or_else(|| DbError("finish_outbox returned no row".into()))?;
            Ok(result.try_get("", "finished")?)
        }
        Dialect::Sqlite => Ok(sql::exec(pool.conn(), statement).await? == 1),
    }
}

/// Lease one batch, hand each row to `deliver`, and finish it with the outcome.
pub async fn relay<F, Fut>(
    pool: &Pool,
    worker: &str,
    limit: i32,
    mut deliver: F,
) -> Result<i32, DbError>
where
    F: FnMut(OutboxRow) -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    let rows = lease_outbox(pool, worker, limit).await?;
    let count = rows.len() as i32;
    for row in rows {
        let outcome = deliver(row.clone()).await;
        finish_outbox(pool, &row, outcome.as_ref().err().map(String::as_str)).await?;
    }
    Ok(count)
}
