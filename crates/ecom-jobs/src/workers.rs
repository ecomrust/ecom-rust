use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use apalis::prelude::{AbortError, BoxDynError};
use ecom_db::{DbError, Pool};
use ecom_kernel::{Db, PluginSnapshot, Plugins, TenantContext, with_plugin_snapshot};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::backend;
use crate::relay::{OutboxRow, RELAY_BATCH, fail_outbox, finish_outbox, lease_outbox, relay};
use crate::schedules::{self, SCHEDULES};
use crate::sql::{self, id, stmt, text};

const MAX_ATTEMPTS: u32 = 8;
const TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobError {
    Retry(String),
    Fatal(String),
}

impl JobError {
    pub fn retry(message: impl fmt::Display) -> Self {
        Self::Retry(message.to_string())
    }

    pub fn fatal(message: impl fmt::Display) -> Self {
        Self::Fatal(message.to_string())
    }
}

impl fmt::Display for JobError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Retry(message) | Self::Fatal(message) => f.write_str(message),
        }
    }
}

impl From<DbError> for JobError {
    fn from(err: DbError) -> Self {
        Self::Retry(err.0)
    }
}

/// What a handler receives. `tenant` is always the store of the source row.
#[derive(Clone)]
pub struct JobCtx {
    pub db: Db,
    pub tenant: Option<TenantContext>,
    /// Outbox row id, or a fresh id for scheduled work.
    pub id: Uuid,
    /// Job name, or the event name for subscribers.
    pub name: String,
    pub payload: Value,
    /// Plugin registry captured when this job started.
    pub snapshot: PluginSnapshot,
}

impl JobCtx {
    pub fn tenant(&self) -> Result<&TenantContext, JobError> {
        self.tenant
            .as_ref()
            .ok_or_else(|| JobError::fatal(format!("{} needs a store", self.name)))
    }
}

async fn job_currency(ctx: &JobCtx) -> Option<String> {
    let tenant = ctx.tenant.as_ref()?;
    let d = ctx.db.pool().dialect();
    let tx = ctx.db.begin_read(tenant).await.ok()?;
    let row = sql::one(
        tx.conn(),
        stmt(
            d,
            "SELECT currency FROM markets WHERE store_id = $1::uuid AND is_default = TRUE",
            "SELECT currency FROM markets WHERE store_id = ? AND is_default = 1",
            vec![id(d, tenant.store_id())],
        ),
    )
    .await
    .ok()?;
    let _ = tx.commit().await;
    row.and_then(|row| row.try_get::<String>("", "currency").ok())
}

type Handler =
    Arc<dyn Fn(JobCtx) -> Pin<Box<dyn Future<Output = Result<(), JobError>> + Send>> + Send + Sync>;

fn handler<F, Fut>(f: F) -> Handler
where
    F: Fn(JobCtx) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), JobError>> + Send + 'static,
{
    Arc::new(move |ctx| Box::pin(f(ctx)))
}

struct Subscriber {
    name: String,
    patterns: Vec<String>,
    handler: Handler,
}

fn matches(pattern: &str, event: &str) -> bool {
    pattern == "*"
        || pattern == event
        || pattern
            .strip_suffix('*')
            .is_some_and(|prefix| prefix.ends_with('.') && event.starts_with(prefix))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct JobEnvelope {
    pub key: String,
    pub id: Uuid,
    pub store_id: Option<Uuid>,
    pub name: String,
    pub payload: String,
    pub subscriber: Option<String>,
    pub attempt: u32,
}

/// Registry of job handlers and event subscribers.
pub struct Jobs {
    db: Db,
    plugins: Option<Arc<Plugins>>,
    handlers: HashMap<String, Handler>,
    subscribers: Vec<Subscriber>,
}

impl Jobs {
    pub fn new(db: Db) -> Self {
        Self {
            db,
            plugins: None,
            handlers: HashMap::new(),
            subscribers: Vec::new(),
        }
    }

    /// Pin the plugin registry at the start of every job.
    pub fn hold_plugins(&mut self, plugins: Arc<Plugins>) -> &mut Self {
        self.plugins = Some(plugins.clone());
        self.handle("plugins.run_job", move |ctx| {
            let plugins = plugins.clone();
            async move {
                let tenant = ctx.tenant()?;
                let mut payload = ctx.payload.clone();
                if let Some(object) = payload.as_object_mut() {
                    object.insert("id".into(), serde_json::json!(ctx.id.to_string()));
                }
                let currency = job_currency(&ctx).await.unwrap_or_else(|| "USD".into());
                let call = ecom_kernel::PluginCall {
                    surface: "job".into(),
                    actor_kind: "system".into(),
                    actor_id: None,
                    currency,
                };
                ecom_kernel::with_plugin_call(call, plugins.run_plugin_job(tenant, &payload))
                    .await
                    .map_err(|err| {
                        if err.code == "fatal" {
                            JobError::fatal(err.message)
                        } else {
                            JobError::retry(err.message)
                        }
                    })?;
                Ok(())
            }
        });
        self
    }

    /// Handle `kind = 'job'` rows named `name`.
    pub fn handle<F, Fut>(&mut self, name: &str, f: F) -> &mut Self
    where
        F: Fn(JobCtx) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), JobError>> + Send + 'static,
    {
        self.handlers.insert(name.trim().to_string(), handler(f));
        self
    }

    /// Deliver matching events to `subscriber`. Patterns are exact names, `<resource>.*`, or `*`.
    pub fn subscribe<F, Fut>(&mut self, subscriber: &str, patterns: &[&str], f: F) -> &mut Self
    where
        F: Fn(JobCtx) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), JobError>> + Send + 'static,
    {
        self.subscribers.push(Subscriber {
            name: subscriber.trim().to_string(),
            patterns: patterns.iter().map(|p| p.trim().to_string()).collect(),
            handler: handler(f),
        });
        self
    }

    /// Run every due schedule and outbox row inline, without background workers or queue tables.
    ///
    /// Failed outbox rows are rescheduled, or marked failed at once on [`JobError::Fatal`].
    /// After draining, the first handler failure is returned as an error.
    ///
    /// A schedule runs once and is then due at its next cron time. To run it again in a test,
    /// move its `job_schedules.next_run_at` back to now before calling `run_once` again.
    pub async fn run_once(&self) -> Result<usize, DbError> {
        let pool = self.db.pool();
        schedules::register(pool).await?;
        let mut total = 0;
        let mut failure: Option<String> = None;
        for schedule in SCHEDULES {
            let Some(claimed) = schedules::claim(pool, schedule).await? else {
                continue;
            };
            if self.handlers.contains_key(schedule.name) {
                for job in claimed.jobs(pool).await? {
                    if let Err(err) = self.perform(&job).await {
                        failure.get_or_insert(format!(
                            "scheduled job {} failed: {err}",
                            schedule.name
                        ));
                    }
                    total += 1;
                }
            }
            claimed.finish(pool).await?;
        }
        loop {
            let rows = lease_outbox(pool, "run_once", RELAY_BATCH).await?;
            if rows.is_empty() {
                break;
            }
            total += rows.len();
            for row in rows {
                let mut outcome = None;
                for job in self.expand(&row) {
                    if let Err(err) = self.perform(&job).await {
                        // A retryable failure keeps the row retryable; finished subscribers are skipped.
                        if outcome.is_none() || matches!(err, JobError::Retry(_)) {
                            outcome = Some(err);
                        }
                    }
                }
                match outcome {
                    None => {
                        finish_outbox(pool, &row, None).await?;
                    }
                    Some(err) => {
                        let message = err.to_string();
                        match err {
                            JobError::Retry(_) => finish_outbox(pool, &row, Some(&message)).await?,
                            JobError::Fatal(_) => fail_outbox(pool, &row, &message).await?,
                        };
                        failure.get_or_insert(format!("{} failed: {message}", row.name));
                    }
                }
            }
        }
        match failure {
            Some(message) => Err(DbError(message)),
            None => Ok(total),
        }
    }

    /// Start the background relay and apalis workers. Dropping the handle stops them.
    pub async fn start(self) -> Result<Workers, DbError> {
        backend::require_tables(self.db.pool()).await?;
        schedules::register(self.db.pool()).await?;
        let runner = Arc::new(Runner { jobs: self });
        let mut tasks = Vec::new();
        let scheduler = runner.clone();
        tasks.push(tokio::spawn(async move {
            loop {
                if let Err(err) = scheduler.schedule().await {
                    eprintln!("job scheduler failed: {err}");
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }));
        for queue in backend::QUEUES {
            let worker = runner.clone();
            tasks.push(tokio::spawn(async move {
                loop {
                    if let Err(err) = backend::work(worker.clone(), queue).await {
                        eprintln!("job worker for {queue} stopped: {err}");
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }));
        }
        tasks.push(tokio::spawn(async move {
            loop {
                match runner.relay().await {
                    Ok(count) if count >= RELAY_BATCH => continue,
                    Ok(_) => {}
                    Err(err) => eprintln!("outbox relay failed: {err}"),
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }));
        Ok(Workers { tasks })
    }

    fn expand(&self, row: &OutboxRow) -> Vec<JobEnvelope> {
        let base = JobEnvelope {
            key: row.id.to_string(),
            id: row.id,
            store_id: Some(row.store_id),
            name: row.name.clone(),
            payload: row.payload.clone(),
            subscriber: None,
            attempt: 1,
        };
        if row.kind == "job" {
            return vec![base];
        }
        self.subscribers
            .iter()
            .filter(|s| s.patterns.iter().any(|p| matches(p, &row.name)))
            .map(|s| JobEnvelope {
                key: format!("{}:{}", row.id, s.name),
                subscriber: Some(s.name.clone()),
                ..base.clone()
            })
            .collect()
    }

    async fn perform(&self, job: &JobEnvelope) -> Result<(), JobError> {
        let (source, handler) = match &job.subscriber {
            Some(subscriber) => {
                let found = self.subscribers.iter().find(|s| &s.name == subscriber);
                let found = found
                    .ok_or_else(|| JobError::fatal(format!("unknown subscriber {subscriber}")))?;
                (subscriber.as_str(), found.handler.clone())
            }
            None => {
                let found = self.handlers.get(&job.name);
                let found =
                    found.ok_or_else(|| JobError::fatal(format!("unknown job {}", job.name)))?;
                (job.name.as_str(), found.clone())
            }
        };
        let payload = serde_json::from_str(&job.payload).map_err(JobError::fatal)?;
        let tenant = job
            .store_id
            .map(|store| TenantContext::new(store, format!("system:{source}")));
        if let Some(tenant) = &tenant {
            if !self.store_is_live(tenant).await? {
                return Ok(());
            }
            if let Some(subscriber) = &job.subscriber
                && self.delivered(tenant, job.id, subscriber).await?
            {
                return Ok(());
            }
        }
        let snapshot = self
            .plugins
            .as_ref()
            .map(|plugins| plugins.snapshot())
            .unwrap_or_default();
        let ctx = JobCtx {
            db: self.db.clone(),
            tenant: tenant.clone(),
            id: job.id,
            name: job.name.clone(),
            payload,
            snapshot: snapshot.clone(),
        };
        let mut task = AbortOnDrop(tokio::spawn(with_plugin_snapshot(snapshot, async move {
            handler(ctx).await
        })));
        match tokio::time::timeout(TIMEOUT, &mut task.0).await {
            Ok(Ok(result)) => result?,
            Ok(Err(err)) => return Err(JobError::retry(format!("job panicked: {err}"))),
            Err(_) => return Err(JobError::retry("job timed out")),
        }
        if let (Some(tenant), Some(subscriber)) = (&tenant, &job.subscriber) {
            self.record_delivery(tenant, job.id, subscriber).await?;
        }
        Ok(())
    }

    async fn store_is_live(&self, tenant: &TenantContext) -> Result<bool, DbError> {
        let d = self.db.pool().dialect();
        let tx = self.db.begin_read(tenant).await?;
        let row = sql::one(
            tx.conn(),
            stmt(
                d,
                "SELECT 1 AS ok FROM stores WHERE id = $1::uuid AND deleted_at IS NULL",
                "SELECT 1 AS ok FROM stores WHERE id = ? AND deleted_at IS NULL",
                vec![id(d, tenant.store_id())],
            ),
        )
        .await?;
        tx.commit().await?;
        Ok(row.is_some())
    }

    async fn delivered(
        &self,
        tenant: &TenantContext,
        event: Uuid,
        subscriber: &str,
    ) -> Result<bool, DbError> {
        let d = self.db.pool().dialect();
        let tx = self.db.begin_read(tenant).await?;
        let row = sql::one(
            tx.conn(),
            stmt(
                d,
                "SELECT 1 AS ok FROM event_deliveries WHERE store_id = $1::uuid AND event_id = $2::uuid AND subscriber = $3",
                "SELECT 1 AS ok FROM event_deliveries WHERE store_id = ? AND event_id = ? AND subscriber = ?",
                vec![id(d, tenant.store_id()), id(d, event), text(subscriber)],
            ),
        )
        .await?;
        tx.commit().await?;
        Ok(row.is_some())
    }

    async fn record_delivery(
        &self,
        tenant: &TenantContext,
        event: Uuid,
        subscriber: &str,
    ) -> Result<(), DbError> {
        let d = self.db.pool().dialect();
        let tx = self.db.begin(tenant).await?;
        sql::exec(
            tx.conn(),
            stmt(
                d,
                "INSERT INTO event_deliveries (store_id, id, event_id, subscriber, completed_at, created_at, updated_at) \
                 VALUES ($1::uuid, $2::uuid, $3::uuid, $4, now(), now(), now()) \
                 ON CONFLICT (store_id, event_id, subscriber) DO NOTHING",
                "INSERT INTO event_deliveries (store_id, id, event_id, subscriber, completed_at, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, datetime('now'), datetime('now'), datetime('now')) \
                 ON CONFLICT (store_id, event_id, subscriber) DO NOTHING",
                vec![
                    id(d, tenant.store_id()),
                    id(d, Uuid::now_v7()),
                    id(d, event),
                    text(subscriber),
                ],
            ),
        )
        .await?;
        tx.commit().await
    }
}

pub(crate) struct Runner {
    jobs: Jobs,
}

impl Runner {
    pub(crate) fn pool(&self) -> &Pool {
        self.jobs.db.pool()
    }

    async fn schedule(&self) -> Result<(), DbError> {
        for schedule in SCHEDULES {
            let Some(claimed) = schedules::claim(self.pool(), schedule).await? else {
                continue;
            };
            // Schedules without a handler stay recorded and skip this run.
            if self.jobs.handlers.contains_key(schedule.name) {
                for job in claimed.jobs(self.pool()).await? {
                    backend::push(self.pool(), job, Duration::ZERO).await?;
                }
            }
            claimed.finish(self.pool()).await?;
        }
        Ok(())
    }

    async fn relay(&self) -> Result<i32, DbError> {
        relay(self.pool(), "ecom-relay", RELAY_BATCH, |row| async move {
            for job in self.jobs.expand(&row) {
                backend::push(self.pool(), job, Duration::ZERO)
                    .await
                    .map_err(|e| e.0)?;
            }
            Ok(())
        })
        .await
    }

    pub(crate) async fn execute(&self, job: JobEnvelope, tries: usize) -> Result<(), BoxDynError> {
        // apalis requeues jobs of dead workers without checking max_attempts.
        if tries > MAX_ATTEMPTS as usize {
            let message = format!("job {} was recovered too many times", job.name);
            eprintln!("{message}");
            return Err(Box::new(AbortError::new(message)));
        }
        match self.jobs.perform(&job).await {
            Ok(()) => Ok(()),
            Err(JobError::Retry(_)) if job.attempt < MAX_ATTEMPTS => {
                // SQLite apalis cannot delay a failed task, so retries are queued as new tasks.
                let delay = Duration::from_secs((1u64 << job.attempt).min(3600));
                let root = job.key.split('#').next().unwrap_or(&job.key).to_string();
                let attempt = job.attempt + 1;
                let next = JobEnvelope {
                    key: format!("{root}#{attempt}"),
                    attempt,
                    ..job
                };
                backend::push(self.pool(), next, delay).await?;
                Ok(())
            }
            Err(err) => {
                eprintln!("job {} failed: {err}", job.name);
                Err(Box::new(AbortError::new(err.to_string())))
            }
        }
    }
}

struct AbortOnDrop<T>(JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Background relay and workers.
pub struct Workers {
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for Workers {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn subscriber_patterns_match_names_and_prefixes() {
        assert!(matches("*", "order.placed"));
        assert!(matches("order.placed", "order.placed"));
        assert!(matches("order.*", "order.placed"));
        assert!(!matches("order.*", "orders.placed"));
        assert!(!matches("order*", "order.placed"));
    }
}
