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

/// Requeue deliveries whose job was lost.
pub async fn recover(db: &Db, tenant: &TenantContext) -> Res<()> {
    let late = sql::unix_now() - GRACE;
    let tx = db.begin_read(tenant).await.map_err(sql::internal)?;
    let rows = all(
        &tx,
        "SELECT id, webhook_endpoint_id FROM webhook_deliveries WHERE store_id = $1 AND status IN ('pending', 'retrying') \
         AND COALESCE(next_attempt_at, updated_at) < $2 ORDER BY webhook_endpoint_id, id LIMIT 500",
        args![late],
    )
    .await?;
    let due = rows.iter().map(|r| Ok((sql::id(&tx, r, "id")?, sql::id(&tx, r, "webhook_endpoint_id")?))).collect::<Res<Vec<_>>>()?;
    sql::commit(tx).await?;
    for (id, endpoint) in due {
        let mut tx = sql::write(db, tenant, "webhook_endpoints").await?;
        sql::one(&tx, "SELECT id FROM webhook_endpoints WHERE store_id = $1 AND id = $2 FOR UPDATE", args![endpoint]).await?;
        let still = sql::one(
            &tx,
            "SELECT id FROM webhook_deliveries WHERE store_id = $1 AND id = $2 AND status IN ('pending', 'retrying') \
             AND COALESCE(next_attempt_at, updated_at) < $3",
            args![id, late],
        )
        .await?;
        if still.is_some() {
            schedule(&mut tx, "webhook_deliveries", crate::webhooks::DELIVER, id, 0).await?;
        }
        sql::commit(tx).await?;
    }
    crate::email::recover(db, tenant, late).await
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
