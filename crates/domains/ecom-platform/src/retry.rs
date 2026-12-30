//! Self-scheduled delivery retries and the sweep that recovers lost ones.

use ecom_kernel::{Db, TenantContext, Tx};
use rand::Rng;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::sql::{self, Res, all, args, exec, get};

pub const RECOVER: &str = "platform.recover_deliveries";
pub const PRUNE_LOGS: &str = "platform.prune_logs";
/// How late a scheduled try may be before the sweep replaces it.
const GRACE: i64 = 120;
const RETENTION: i64 = 30 * 86_400;
/// Unfinished deliveries older than this are given up.
const MAX_AGE: i64 = 86_400;

/// Seconds a delivery may be overdue before its next recovery, doubling with each one up to an hour.
fn grace(recoveries: i32) -> i64 {
    (GRACE << recoveries.clamp(0, 5)).min(3600)
}

/// Overdue deliveries of `table` that are due for recovery.
pub(crate) async fn overdue(tx: &Tx, table: &str, open: &str, extra: &str) -> Res<Vec<sea_orm::QueryResult>> {
    let now = sql::unix_now();
    let mut cases = String::new();
    for n in 0..5 {
        cases.push_str(&format!("WHEN {n} THEN "));
        cases.push_str(&format!("${}", n + 2));
        cases.push(' ');
    }
    let mut binds: Vec<sql::Arg> = (0..5).map(|n| (now - grace(n)).into()).collect();
    binds.push((now - grace(5)).into());
    all(
        tx,
        &format!(
            "SELECT id{extra} FROM {table} WHERE store_id = $1 AND {open} AND next_attempt_at < $2 \
             AND next_attempt_at < CASE recoveries {cases}ELSE $7 END ORDER BY next_attempt_at LIMIT 200"
        ),
        binds,
    )
    .await
}

/// Whether delivery `id` is still overdue for recovery.
pub(crate) async fn still_overdue(tx: &Tx, table: &str, open: &str, id: Uuid) -> Res<bool> {
    let Some(row) = sql::one(tx, &format!("SELECT recoveries FROM {table} WHERE store_id = $1 AND id = $2 AND {open}"), args![id]).await? else {
        return Ok(false);
    };
    let late = sql::unix_now() - grace(get(&row, "recoveries")?);
    Ok(sql::one(tx, &format!("SELECT id FROM {table} WHERE store_id = $1 AND id = $2 AND next_attempt_at < $3"), args![id, late]).await?.is_some())
}

/// Replace a lost job and lengthen the wait before the next recovery.
pub(crate) async fn requeue(tx: &mut Tx, table: &str, job: &str, id: Uuid) -> Res<()> {
    exec(tx, &format!("UPDATE {table} SET recoveries = recoveries + 1 WHERE store_id = $1 AND id = $2"), args![id]).await?;
    schedule(tx, table, job, id, 0).await
}

/// Whether a delivery created at `created` is past the age limit.
pub(crate) async fn expired(tx: &Tx, table: &str, id: Uuid) -> Res<bool> {
    Ok(sql::one(tx, &format!("SELECT id FROM {table} WHERE store_id = $1 AND id = $2 AND created_at < $3"), args![id, sql::unix_now() - MAX_AGE]).await?.is_some())
}

/// Seconds before the next try after `attempt` failures: 2s doubling to an hour, with 20% jitter.
pub fn backoff(attempt: i32) -> i64 {
    let base = (2i64 << (attempt.clamp(1, 12) - 1)).min(3600) as f64;
    let jitter = rand::thread_rng().gen_range(0.8..1.2);
    (base * jitter).round().max(2.0) as i64
}

/// Queue `job` for delivery `id` after `delay` seconds. Only the newest schedule runs.
pub async fn schedule(tx: &mut Tx, table: &str, job: &str, id: Uuid, delay: i64) -> Res<()> {
    let at = sql::unix_now() + delay;
    let row = sql::one(
        tx,
        &format!("UPDATE {table} SET schedule = schedule + 1, next_attempt_at = $3 WHERE store_id = $1 AND id = $2 RETURNING schedule"),
        args![id, at],
    )
    .await?
    .ok_or_else(|| sql::internal("delivery is missing"))?;
    let schedule: i32 = get(&row, "schedule")?;
    let queued = tx
        .enqueue(job, &json!({"delivery_id": id, "schedule": schedule}).to_string())
        .await
        .map_err(sql::internal)?;
    if delay > 0 {
        exec(tx, "UPDATE outbox_events SET available_at = $3 WHERE store_id = $1 AND id = $2", args![queued, at]).await?;
    }
    Ok(())
}

/// The schedule a job payload names. Jobs queued before schedules existed run as the current one.
pub fn scheduled(payload: &Value) -> Option<i32> {
    payload["schedule"].as_i64().and_then(|n| i32::try_from(n).ok())
}

/// Requeue deliveries whose job was lost and wake parked webhook deliveries.
pub async fn recover(db: &Db, runtime: &ecom_kernel::network::WebhookRuntime, tenant: &TenantContext) -> Res<()> {
    const OPEN: &str = "status IN ('pending', 'retrying')";
    let tx = db.begin_read(tenant).await.map_err(sql::internal)?;
    let rows = overdue(&tx, "webhook_deliveries", OPEN, ", webhook_endpoint_id").await?;
    let due = rows.iter().map(|r| Ok((sql::id(&tx, r, "id")?, sql::id(&tx, r, "webhook_endpoint_id")?))).collect::<Res<Vec<_>>>()?;
    sql::commit(tx).await?;
    for (id, endpoint) in due {
        let mut tx = sql::write(db, tenant, "webhook_endpoints").await?;
        sql::one(&tx, "SELECT id FROM webhook_endpoints WHERE store_id = $1 AND id = $2 FOR UPDATE", args![endpoint]).await?;
        if still_overdue(&tx, "webhook_deliveries", OPEN, id).await? {
            requeue(&mut tx, "webhook_deliveries", crate::webhooks::DELIVER, id).await?;
        }
        sql::commit(tx).await?;
    }
    crate::webhooks::wake_parked(db, runtime, tenant).await?;
    crate::csv::recover(db, tenant).await?;
    crate::email::recover(db, tenant, sql::unix_now() - GRACE).await
}

/// Delete finished deliveries older than 30 days.
pub async fn prune_logs(db: &Db, tenant: &TenantContext) -> Res<()> {
    let cutoff = sql::unix_now() - RETENTION;
    for (table, finished) in [
        ("webhook_deliveries", "status IN ('succeeded', 'failed', 'canceled')"),
        ("email_deliveries", "(status IN ('sent', 'skipped') OR (status = 'failed' AND next_attempt_at IS NULL))"),
    ] {
        loop {
            let tx = sql::write(db, tenant, table).await?;
            let deleted = exec(
                &tx,
                &format!(
                    "DELETE FROM {table} WHERE store_id = $1 AND id IN (SELECT id FROM {table} \
                     WHERE store_id = $1 AND created_at < $2 AND {finished} LIMIT 1000)"
                ),
                args![cutoff],
            )
            .await?;
            sql::commit(tx).await?;
            if deleted < 1000 {
                break;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn backoff_doubles_with_jitter() {
        for _ in 0..50 {
            assert!((2..=2).contains(&super::backoff(1)));
            assert!((13..=19).contains(&super::backoff(4)));
            assert!(super::backoff(40) <= 4320);
        }
    }
}
