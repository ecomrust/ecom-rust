use std::time::{SystemTime, UNIX_EPOCH};

use ecom_db::{DbError, Dialect, Pool};
use uuid::Uuid;

use crate::sql::{self, stmt, text};
use crate::workers::JobEnvelope;

pub const PRUNE_OUTBOX: &str = "kernel.prune_outbox";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScheduleScope {
    Global,
    PerStore,
}

#[derive(Debug, Clone, Copy)]
pub struct Schedule {
    pub name: &'static str,
    pub cron: &'static str,
    pub scope: ScheduleScope,
}

const fn per_store(name: &'static str, cron: &'static str) -> Schedule {
    Schedule {
        name,
        cron,
        scope: ScheduleScope::PerStore,
    }
}

pub const SCHEDULES: [Schedule; 9] = [
    per_store("inventory.expire_reservations", "* * * * *"),
    per_store("inventory.recount_levels", "10 3 * * *"),
    per_store("payments.expire_sessions", "*/5 * * * *"),
    per_store("payments.flag_stale_operations", "*/5 * * * *"),
    per_store("orders.finalize_stale_drafts", "*/5 * * * *"),
    per_store("platform.recover_deliveries", "* * * * *"),
    per_store("platform.prune_logs", "10 4 * * *"),
    per_store("marketplace.ensure_defaults", "20 4 * * *"),
    Schedule {
        name: PRUNE_OUTBOX,
        cron: "15 * * * *",
        scope: ScheduleScope::Global,
    },
];

fn field_matches(field: &str, value: i64, max: i64) -> Option<bool> {
    if field == "*" {
        return Some(true);
    }
    if let Some(step) = field.strip_prefix("*/") {
        let step: i64 = step.parse().ok().filter(|s| *s > 0)?;
        return Some(value % step == 0);
    }
    let fixed: i64 = field.parse().ok().filter(|f| (0..max).contains(f))?;
    Some(fixed == value)
}

/// Seconds from `now` until the next matching UTC minute.
// shortcut: only minute and hour fields vary, add day fields when a schedule needs them.
pub(crate) fn seconds_until_next(cron: &str, now: i64) -> Option<i64> {
    let fields: Vec<&str> = cron.split_whitespace().collect();
    let [minute, hour, "*", "*", "*"] = fields[..] else {
        return None;
    };
    let start = now - now.rem_euclid(60);
    for offset in 1..=24 * 60 {
        let at = start + offset * 60;
        let of_day = at.rem_euclid(86_400);
        if field_matches(minute, of_day % 3600 / 60, 60)? && field_matches(hour, of_day / 3600, 24)?
        {
            return Some(at - now);
        }
    }
    None
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

/// Record every schedule. New schedules are due at once.
pub(crate) async fn register(pool: &Pool) -> Result<(), DbError> {
    for schedule in SCHEDULES {
        sql::exec(
            pool.conn(),
            stmt(
                pool.dialect(),
                "INSERT INTO job_schedules (name, cron, next_run_at, created_at, updated_at) \
                 VALUES ($1, $2, now(), now(), now()) \
                 ON CONFLICT (name) DO UPDATE SET cron = EXCLUDED.cron",
                "INSERT INTO job_schedules (name, cron, next_run_at, created_at, updated_at) \
                 VALUES (?, ?, datetime('now'), datetime('now'), datetime('now')) \
                 ON CONFLICT (name) DO UPDATE SET cron = excluded.cron",
                vec![text(schedule.name), text(schedule.cron)],
            ),
        )
        .await?;
    }
    Ok(())
}

pub(crate) struct Claimed {
    pub schedule: Schedule,
    cron: String,
    scheduled: String,
    lease: String,
}

pub(crate) async fn claim(pool: &Pool, schedule: Schedule) -> Result<Option<Claimed>, DbError> {
    let lease = Uuid::now_v7().to_string();
    let row = sql::one(
        pool.conn(),
        stmt(
            pool.dialect(),
            "UPDATE job_schedules SET lease_owner = $1, lease_until = now() + interval '60 seconds' \
             WHERE name = $2 AND enabled AND next_run_at <= now() \
               AND (lease_until IS NULL OR lease_until < now()) \
             RETURNING cron, extract(epoch FROM next_run_at)::text AS scheduled",
            "UPDATE job_schedules SET lease_owner = ?, lease_until = datetime('now', '+60 seconds') \
             WHERE name = ? AND enabled = 1 AND next_run_at <= datetime('now') \
               AND (lease_until IS NULL OR lease_until < datetime('now')) \
             RETURNING cron, next_run_at AS scheduled",
            vec![text(&lease), text(schedule.name)],
        ),
    )
    .await?;
    row.map(|row| {
        Ok(Claimed {
            schedule,
            cron: row.try_get("", "cron")?,
            scheduled: row.try_get("", "scheduled")?,
            lease,
        })
    })
    .transpose()
}

impl Claimed {
    pub(crate) async fn jobs(&self, pool: &Pool) -> Result<Vec<JobEnvelope>, DbError> {
        let stores: Vec<Option<Uuid>> = match self.schedule.scope {
            ScheduleScope::Global => vec![None],
            ScheduleScope::PerStore => all_stores(pool).await?.into_iter().map(Some).collect(),
        };
        Ok(stores
            .into_iter()
            .map(|store_id| JobEnvelope {
                key: format!(
                    "{}:{}:{}",
                    self.schedule.name,
                    self.scheduled,
                    store_id.map(|s| s.to_string()).unwrap_or_default()
                ),
                id: Uuid::now_v7(),
                store_id,
                name: self.schedule.name.to_string(),
                payload: "{}".into(),
                subscriber: None,
                attempt: 1,
            })
            .collect())
    }

    pub(crate) async fn finish(self, pool: &Pool) -> Result<(), DbError> {
        let wait = seconds_until_next(&self.cron, unix_now()).unwrap_or(3600);
        let d = pool.dialect();
        let delay = match d {
            Dialect::Postgres => wait.into(),
            Dialect::Sqlite => format!("+{wait} seconds").into(),
        };
        sql::exec(
            pool.conn(),
            stmt(
                d,
                "UPDATE job_schedules SET last_run_at = now(), updated_at = now(), \
                 next_run_at = now() + make_interval(secs => $1::bigint), \
                 lease_owner = NULL, lease_until = NULL WHERE name = $2 AND lease_owner = $3",
                "UPDATE job_schedules SET last_run_at = datetime('now'), updated_at = datetime('now'), \
                 next_run_at = datetime('now', ?), \
                 lease_owner = NULL, lease_until = NULL WHERE name = ? AND lease_owner = ?",
                vec![delay, text(self.schedule.name), text(&self.lease)],
            ),
        )
        .await?;
        Ok(())
    }
}

async fn all_stores(pool: &Pool) -> Result<Vec<Uuid>, DbError> {
    const PAGE: i32 = 500;
    let mut stores = Vec::new();
    loop {
        let page = ecom_db::system::list_store_ids(
            pool.conn(),
            pool.dialect(),
            stores.last().copied(),
            PAGE,
        )
        .await?;
        let done = page.len() < PAGE as usize;
        stores.extend(page);
        if done {
            return Ok(stores);
        }
    }
}

/// Delete dispatched outbox rows and delivery markers older than `retention_secs`,
/// expired dedupe keys, and old finished queue rows. Returns the number of outbox rows deleted.
pub async fn prune_outbox(pool: &Pool, retention_secs: i64) -> Result<i64, DbError> {
    if retention_secs <= 0 {
        return Err(DbError("outbox retention must be positive".into()));
    }
    let d = pool.dialect();
    let conn = pool.conn();
    let pruned = match d {
        Dialect::Postgres => {
            let row = sql::one(
                conn,
                stmt(
                    d,
                    "SELECT prune_outbox($1::bigint) AS n",
                    "",
                    vec![retention_secs.into()],
                ),
            )
            .await?
            .ok_or_else(|| DbError("prune_outbox returned no row".into()))?;
            row.try_get("", "n")?
        }
        Dialect::Sqlite => {
            let cutoff = format!("-{retention_secs} seconds");
            let pruned = sql::exec(
                conn,
                stmt(
                    d,
                    "",
                    "DELETE FROM outbox_events WHERE status = 'dispatched' AND dispatched_at < datetime('now', ?)",
                    vec![text(&cutoff)],
                ),
            )
            .await?;
            sql::exec(
                conn,
                stmt(
                    d,
                    "",
                    "DELETE FROM event_deliveries WHERE completed_at < datetime('now', ?)",
                    vec![text(&cutoff)],
                ),
            )
            .await?;
            pruned as i64
        }
    };
    sql::exec(
        conn,
        stmt(
            d,
            "DELETE FROM job_dedupes WHERE expires_at < now()",
            "DELETE FROM job_dedupes WHERE expires_at < datetime('now')",
            vec![],
        ),
    )
    .await?;
    // Queue idempotency keys must outlive the 7-day dedupe rows.
    crate::backend::prune_finished(pool, retention_secs.max(7 * 86_400)).await?;
    Ok(pruned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cron_finds_the_next_minute() {
        // 1970-01-01 00:00:30 UTC
        assert_eq!(seconds_until_next("* * * * *", 30), Some(30));
        assert_eq!(seconds_until_next("*/5 * * * *", 0), Some(300));
        assert_eq!(seconds_until_next("10 3 * * *", 0), Some(3 * 3600 + 600));
        assert_eq!(seconds_until_next("0 0 * * *", 0), Some(86_400));
        assert_eq!(seconds_until_next("61 * * * *", 0), None);
        assert_eq!(seconds_until_next("0 0 1 * *", 0), None);
        for schedule in SCHEDULES {
            assert!(seconds_until_next(schedule.cron, 0).is_some());
        }
    }
}
