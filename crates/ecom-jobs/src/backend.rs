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

const QUEUE: &str = "default";

fn postgres_storage(pool: &Pool) -> PostgresStorage<JobEnvelope> {
    PostgresStorage::new(pool.conn().get_postgres_connection_pool())
        .with_config(apalis_postgres::Config::default().queue(QUEUE))
}

fn sqlite_storage(pool: &Pool) -> SqliteStorage<JobEnvelope> {
    SqliteStorage::new(pool.conn().get_sqlite_connection_pool())
        .with_config(apalis_sqlite::Config::default().queue(QUEUE))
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
        Dialect::Postgres => postgres_storage(pool)
            .push_task(task)
            .await
            .map_err(|e| e.to_string()),
        Dialect::Sqlite => sqlite_storage(pool)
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
                vec![text(QUEUE), text(&key)],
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
pub(crate) async fn work(runner: Arc<Runner>) -> Result<(), DbError> {
    let pool = runner.pool().clone();
    let name = format!("ecom-jobs-{}", uuid::Uuid::now_v7());
    let poll = Duration::from_secs(1);
    match pool.dialect() {
        Dialect::Postgres => {
            WorkerBuilder::new(name)
                .backend(postgres_storage(&pool).poll_with_interval(poll))
                .concurrency(10)
                .data(runner)
                .build(execute)
                .run()
                .await
        }
        Dialect::Sqlite => {
            WorkerBuilder::new(name)
                .backend(sqlite_storage(&pool).poll_with_interval(poll))
                .concurrency(10)
                .data(runner)
                .build(execute)
                .run()
                .await
        }
    }
    .map_err(|e| DbError(e.to_string()))
}

async fn execute(job: JobEnvelope, runner: Data<Arc<Runner>>) -> Result<(), BoxDynError> {
    runner.execute(job).await
}
