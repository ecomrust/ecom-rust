use std::sync::Arc;
use std::time::Duration;

use apalis::prelude::*;
use apalis_postgres::PostgresStorage;
use apalis_sqlite::SqliteStorage;
use ecom_db::{DbError, Dialect, Pool};

use crate::sql::{self, stmt, text};
use crate::workers::{JobEnvelope, Runner};

/// Create Apalis tables on the primary database. PostgreSQL objects stay in `apalis`.
pub async fn setup(url: &str) -> Result<(), DbError> {
    if ecom_db::Dialect::is_sqlite_url(url) {
        let pool = apalis_sqlite::SqlitePool::connect(url)
            .await
            .map_err(|e| DbError(e.to_string()))?;
        apalis_sqlite::SqliteStorage::<()>::setup(&pool)
            .await
            .map_err(|e| DbError(e.to_string()))?;
        return Ok(());
    }
    let pool = apalis_postgres::PgPool::connect(url)
        .await
        .map_err(|e| DbError(e.to_string()))?;
    apalis_postgres::PostgresStorage::<()>::setup(&pool)
        .await
        .map_err(|e| DbError(e.to_string()))?;
    sqlx::query("GRANT USAGE ON SCHEMA apalis TO ecom_app")
        .execute(&pool)
        .await
        .map_err(|e| DbError(e.to_string()))?;
    sqlx::query("GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA apalis TO ecom_app")
        .execute(&pool)
        .await
        .map_err(|e| DbError(e.to_string()))?;
    sqlx::query("GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA apalis TO ecom_app")
        .execute(&pool)
        .await
        .map_err(|e| DbError(e.to_string()))?;
    sqlx::query("GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA apalis TO ecom_app")
        .execute(&pool)
        .await
        .map_err(|e| DbError(e.to_string()))?;
    Ok(())
}

pub async fn wire_primary(url: &str) -> Result<(), DbError> {
    setup(url).await
}

/// Each queue has its own workers, so slow work on one cannot hold up the others.
pub const QUEUES: [&str; 3] = ["default", "mail", "webhooks"];

/// The queue a job or subscriber runs on.
pub fn queue_of(name: &str) -> &'static str {
    match name {
        "webhooks.deliver" | "webhooks.fan_out" => "webhooks",
        "orders.send_email" | "email.dispatch" | "email.retry" => "mail",
        _ => "default",
    }
}

fn concurrency(queue: &str) -> usize {
    if queue == "mail" { 5 } else { 10 }
}

// One job per fetch keeps apalis heartbeats and result writes running while workers are busy.
fn postgres_storage(pool: &Pool, queue: &str) -> PostgresStorage<JobEnvelope> {
    PostgresStorage::new(pool.conn().get_postgres_connection_pool()).with_config(
        apalis_postgres::Config::default()
            .queue(queue)
            .batch_size(1),
    )
}

fn sqlite_storage(pool: &Pool, queue: &str) -> SqliteStorage<JobEnvelope> {
    SqliteStorage::new(pool.conn().get_sqlite_connection_pool())
        .with_config(apalis_sqlite::Config::default().queue(queue).batch_size(1))
}

pub(crate) async fn require_tables(pool: &Pool) -> Result<(), DbError> {
    sql::one(
        pool.conn(),
        stmt(
            pool.dialect(),
            "SELECT 1 AS ok FROM apalis.jobs LIMIT 1",
            "SELECT 1 AS ok FROM Jobs LIMIT 1",
            vec![],
        ),
    )
    .await
    .map(|_| ())
    .map_err(|e| DbError(format!("job tables are missing; run ecom migrate: {e}")))
}

/// Queue `job` once per `job.key`.
pub(crate) async fn push(pool: &Pool, job: JobEnvelope, delay: Duration) -> Result<(), DbError> {
    let d = pool.dialect();
    let key = job.key.clone();
    let queue = queue_of(job.subscriber.as_deref().unwrap_or(&job.name));
    let seen = sql::one(
        pool.conn(),
        stmt(
            d,
            "SELECT 1 AS ok FROM job_dedupes WHERE key = $1 AND expires_at > now()",
            "SELECT 1 AS ok FROM job_dedupes WHERE key = ? AND expires_at > datetime('now')",
            vec![text(&key)],
        ),
    )
    .await?;
    if seen.is_some() {
        return Ok(());
    }
    // The queue key covers a crash between queueing and recording the dedupe row.
    let task = TaskBuilder::new(job)
        .idempotency_key(&key)
        .max_attempts(8)
        .run_after(delay)
        .build();
    let pushed = match d {
        Dialect::Postgres => postgres_storage(pool, queue)
            .push_task(task)
            .await
            .map_err(|e| e.to_string()),
        Dialect::Sqlite => sqlite_storage(pool, queue)
            .push_task(task)
            .await
            .map_err(|e| e.to_string()),
    };
    if let Err(err) = pushed {
        let queued = sql::one(
            pool.conn(),
            stmt(
                d,
                "SELECT 1 AS ok FROM apalis.jobs WHERE job_type = $1 AND idempotency_key = $2",
                "SELECT 1 AS ok FROM Jobs WHERE job_type = ? AND idempotency_key = ?",
                vec![text(queue), text(&key)],
            ),
        )
        .await?;
        if queued.is_none() {
            return Err(DbError(err));
        }
    }
    sql::exec(
        pool.conn(),
        stmt(
            d,
            "INSERT INTO job_dedupes (key, created_at, expires_at) \
             VALUES ($1, now(), now() + interval '7 days') ON CONFLICT (key) DO NOTHING",
            "INSERT INTO job_dedupes (key, created_at, expires_at) \
             VALUES (?, datetime('now'), datetime('now', '+7 days')) ON CONFLICT (key) DO NOTHING",
            vec![text(&key)],
        ),
    )
    .await?;
    Ok(())
}

/// Run one apalis worker until it stops.
pub(crate) async fn work(runner: Arc<Runner>, queue: &'static str) -> Result<(), DbError> {
    let pool = runner.pool().clone();
    let name = format!("ecom-jobs-{}", uuid::Uuid::now_v7());
    let poll = Duration::from_secs(1);
    match pool.dialect() {
        Dialect::Postgres => {
            WorkerBuilder::new(name)
                .backend(postgres_storage(&pool, queue).poll_with_interval(poll))
                .concurrency(concurrency(queue))
                .data(runner)
                .build(execute)
                .run()
                .await
        }
        Dialect::Sqlite => {
            WorkerBuilder::new(name)
                .backend(sqlite_storage(&pool, queue).poll_with_interval(poll))
                .concurrency(concurrency(queue))
                .data(runner)
                .build(execute)
                .run()
                .await
        }
    }
    .map_err(|e| DbError(e.to_string()))
}

async fn execute(
    job: JobEnvelope,
    attempt: Attempt,
    runner: Data<Arc<Runner>>,
) -> Result<(), BoxDynError> {
    runner.execute(job, attempt.current()).await
}

/// Delete finished queue rows older than `retention_secs`.
pub(crate) async fn prune_finished(pool: &Pool, retention_secs: i64) -> Result<(), DbError> {
    let d = pool.dialect();
    // Inline runners may prune a database that has no queue tables.
    let exists = sql::one(
        pool.conn(),
        stmt(
            d,
            "SELECT 1 AS ok WHERE to_regclass('apalis.jobs') IS NOT NULL",
            "SELECT 1 AS ok FROM sqlite_master WHERE type = 'table' AND name = 'Jobs'",
            vec![],
        ),
    )
    .await?;
    if exists.is_none() {
        return Ok(());
    }
    sql::exec(
        pool.conn(),
        stmt(
            d,
            "DELETE FROM apalis.jobs WHERE (status IN ('Done', 'Killed') \
               OR (status = 'Failed' AND attempts >= max_attempts)) \
             AND done_at < now() - make_interval(secs => $1::bigint)",
            "DELETE FROM Jobs WHERE (status IN ('Done', 'Killed') \
               OR (status = 'Failed' AND attempts >= max_attempts)) \
             AND done_at < CAST(strftime('%s', 'now') AS INTEGER) - ?",
            vec![retention_secs.into()],
        ),
    )
    .await?;
    Ok(())
}
