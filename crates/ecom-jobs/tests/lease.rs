use ecom_db::{Dialect, Pool};
use ecom_jobs::{JobCtx, JobError, Jobs, finish_outbox, lease_outbox, relay};
use ecom_kernel::{Db, TenantContext};
use ecom_test_support::{TestDb, seed_two_stores};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement, Value};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

fn backend(pool: &Pool) -> DatabaseBackend {
    match pool.dialect() {
        Dialect::Postgres => DatabaseBackend::Postgres,
        Dialect::Sqlite => DatabaseBackend::Sqlite,
    }
}

fn uuid(pool: &Pool, id: Uuid) -> Value {
    match pool.dialect() {
        Dialect::Postgres => id.to_string().into(),
        Dialect::Sqlite => id.as_bytes().to_vec().into(),
    }
}

fn pick<'a>(pool: &Pool, postgres: &'a str, sqlite: &'a str) -> &'a str {
    match pool.dialect() {
        Dialect::Postgres => postgres,
        Dialect::Sqlite => sqlite,
    }
}

async fn fixture() -> (TestDb, Db, TenantContext) {
    let test = TestDb::new().await;
    let seeded = seed_two_stores(test.db()).await.unwrap();
    let db = Db::new(test.db().clone());
    (test, db, TenantContext::new(seeded.store_a, "system:test"))
}

async fn emit(db: &Db, ctx: &TenantContext, name: &str) -> Uuid {
    let mut tx = db.begin(ctx).await.unwrap();
    let id = tx.emit(name, "{}").await.unwrap();
    tx.commit().await.unwrap();
    id
}

async fn column(db: &Db, ctx: &TenantContext, id: Uuid, name: &str) -> String {
    let pool = db.pool();
    let sql = match pool.dialect() {
        Dialect::Postgres => format!(
            "SELECT COALESCE({name}::text, '') AS v FROM outbox_events WHERE store_id = $1::uuid AND id = $2::uuid"
        ),
        Dialect::Sqlite => format!(
            "SELECT COALESCE(CAST({name} AS TEXT), '') AS v FROM outbox_events WHERE store_id = ? AND id = ?"
        ),
    };
    let tx = db.begin_read(ctx).await.unwrap();
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(pool),
            sql,
            [uuid(pool, ctx.store_id()), uuid(pool, id)],
        ))
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    row.try_get("", "v").unwrap()
}

async fn update(db: &Db, ctx: &TenantContext, postgres: &str, sqlite: &str) {
    let pool = db.pool();
    let sql = format!(
        "UPDATE outbox_events SET {} WHERE store_id = {}",
        pick(pool, postgres, sqlite),
        pick(pool, "$1::uuid", "?")
    );
    let tx = db.begin(ctx).await.unwrap();
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(pool),
            sql,
            [uuid(pool, ctx.store_id())],
        ))
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn lease_two_workers_one_row() {
    let (test, db, ctx) = fixture().await;
    let id = emit(&db, &ctx, "store.updated").await;
    let (a, b) = tokio::join!(
        lease_outbox(test.db(), "a", 10),
        lease_outbox(test.db(), "b", 10)
    );
    let rows: Vec<_> = a.unwrap().into_iter().chain(b.unwrap()).collect();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].id, rows[0].store_id), (id, ctx.store_id()));
    assert_eq!(rows[0].kind, "event");
    assert_eq!(column(&db, &ctx, id, "status").await, "claimed");
    assert_eq!(column(&db, &ctx, id, "dispatched_at").await, "");
    assert!(lease_outbox(test.db(), "c", 10).await.unwrap().is_empty());
}

#[tokio::test]
async fn finish_replay_is_noop() {
    let (test, db, ctx) = fixture().await;
    let id = emit(&db, &ctx, "store.updated").await;
    let row = lease_outbox(test.db(), "a", 10).await.unwrap().remove(0);
    let (first, second) = tokio::join!(
        finish_outbox(test.db(), &row, None),
        finish_outbox(test.db(), &row, None)
    );
    assert_ne!(first.unwrap(), second.unwrap());
    let dispatched = column(&db, &ctx, id, "dispatched_at").await;
    assert!(!finish_outbox(test.db(), &row, Some("late")).await.unwrap());
    assert_eq!(column(&db, &ctx, id, "status").await, "dispatched");
    assert_eq!(column(&db, &ctx, id, "dispatched_at").await, dispatched);
    assert_eq!(column(&db, &ctx, id, "attempts").await, "0");
}

#[tokio::test]
async fn expired_lease_moves_to_a_new_worker() {
    let (test, db, ctx) = fixture().await;
    let id = emit(&db, &ctx, "store.updated").await;
    let stale = lease_outbox(test.db(), "a", 10).await.unwrap().remove(0);
    update(
        &db,
        &ctx,
        "claimed_until = now() - interval '1 second'",
        "claimed_until = datetime('now', '-1 second')",
    )
    .await;
    let fresh = lease_outbox(test.db(), "a", 10).await.unwrap().remove(0);
    assert!(!finish_outbox(test.db(), &stale, None).await.unwrap());
    assert_eq!(column(&db, &ctx, id, "status").await, "claimed");
    assert!(finish_outbox(test.db(), &fresh, None).await.unwrap());
}

#[tokio::test]
async fn failed_delivery_reschedules_then_fails() {
    let (test, db, ctx) = fixture().await;
    let id = emit(&db, &ctx, "store.updated").await;
    let count = relay(test.db(), "a", 10, |_| async { Err("boom".to_string()) })
        .await
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(column(&db, &ctx, id, "status").await, "pending");
    assert_eq!(column(&db, &ctx, id, "attempts").await, "1");
    assert_eq!(column(&db, &ctx, id, "last_error").await, "boom");

    update(
        &db,
        &ctx,
        "available_at = now() + interval '1 hour'",
        "available_at = datetime('now', '+1 hour')",
    )
    .await;
    assert!(lease_outbox(test.db(), "a", 10).await.unwrap().is_empty());

    update(
        &db,
        &ctx,
        "attempts = 19, available_at = now()",
        "attempts = 19, available_at = datetime('now')",
    )
    .await;
    relay(test.db(), "a", 10, |_| async { Err("again".to_string()) })
        .await
        .unwrap();
    assert_eq!(column(&db, &ctx, id, "status").await, "failed");
}

#[tokio::test]
async fn enqueue_writes_a_job_with_the_transaction() {
    let (test, db, ctx) = fixture().await;
    let mut tx = db.begin(&ctx).await.unwrap();
    tx.enqueue("orders.settle", "{}").await.unwrap();
    tx.rollback().await.unwrap();
    assert!(lease_outbox(test.db(), "a", 10).await.unwrap().is_empty());

    let mut tx = db.begin(&ctx).await.unwrap();
    assert!(tx.enqueue("  ", "{}").await.is_err());
    let id = tx.enqueue(" orders.settle ", r#"{"n":1}"#).await.unwrap();
    tx.commit().await.unwrap();
    let row = lease_outbox(test.db(), "a", 10).await.unwrap().remove(0);
    assert_eq!(row.id, id);
    assert_eq!(
        (row.kind.as_str(), row.name.as_str()),
        ("job", "orders.settle")
    );
    assert!(row.payload.contains("\"n\""));
}

type Seen = Arc<Mutex<Vec<(Uuid, String)>>>;

fn recorder(seen: &Seen) -> impl Fn(JobCtx) -> std::future::Ready<Result<(), JobError>> + use<> {
    let seen = seen.clone();
    move |ctx| {
        let store = ctx.tenant().unwrap().store_id();
        seen.lock().unwrap().push((store, ctx.name.clone()));
        std::future::ready(Ok(()))
    }
}

#[tokio::test]
async fn run_once_drains_without_worker() {
    let (_test, db, ctx) = fixture().await;
    let event = emit(&db, &ctx, "order.placed").await;
    let mut tx = db.begin(&ctx).await.unwrap();
    let job = tx.enqueue("orders.settle", "{}").await.unwrap();
    tx.commit().await.unwrap();

    let seen = Seen::default();
    let mut jobs = Jobs::new(db.clone());
    jobs.subscribe("mail.confirm", &["order.*"], recorder(&seen))
        .handle("orders.settle", recorder(&seen));
    assert_eq!(jobs.run_once().await.unwrap(), 2);
    assert_eq!(jobs.run_once().await.unwrap(), 0);
    let store = ctx.store_id();
    assert_eq!(
        *seen.lock().unwrap(),
        [
            (store, "order.placed".to_string()),
            (store, "orders.settle".to_string())
        ]
    );
    assert_eq!(column(&db, &ctx, event, "status").await, "dispatched");
    assert_eq!(column(&db, &ctx, job, "status").await, "dispatched");

    // A redelivered event skips subscribers that already finished.
    update(&db, &ctx, "status = 'pending'", "status = 'pending'").await;
    seen.lock().unwrap().clear();
    jobs.run_once().await.unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        [(store, "orders.settle".to_string())]
    );
}

#[tokio::test]
async fn run_once_reschedules_failed_jobs() {
    let (_test, db, ctx) = fixture().await;
    let mut tx = db.begin(&ctx).await.unwrap();
    let job = tx.enqueue("orders.settle", "{}").await.unwrap();
    tx.commit().await.unwrap();
    let mut jobs = Jobs::new(db.clone());
    jobs.handle("orders.settle", |_| async { Err(JobError::retry("later")) });
    jobs.run_once().await.unwrap();
    assert_eq!(column(&db, &ctx, job, "status").await, "pending");
    assert_eq!(column(&db, &ctx, job, "last_error").await, "later");
}

#[tokio::test]
async fn background_workers_deliver_each_row_once() {
    let (test, db, ctx) = fixture().await;
    ecom_jobs::setup(test.owner_url()).await.unwrap();
    let seen = Seen::default();
    let mut jobs = Jobs::new(db.clone());
    jobs.subscribe("mail.confirm", &["*"], recorder(&seen))
        .handle("orders.settle", recorder(&seen));
    let workers = jobs.start().await.unwrap();

    let event = emit(&db, &ctx, "order.placed").await;
    let mut tx = db.begin(&ctx).await.unwrap();
    tx.enqueue("orders.settle", "{}").await.unwrap();
    tx.commit().await.unwrap();
    wait_for(&seen, 2).await;
    assert_eq!(column(&db, &ctx, event, "status").await, "dispatched");

    // Replaying dispatched rows is absorbed by the dedupe keys.
    update(&db, &ctx, "status = 'pending'", "status = 'pending'").await;
    emit(&db, &ctx, "order.canceled").await;
    wait_for(&seen, 3).await;
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    drop(workers);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3, "{seen:?}");
    assert_eq!(seen[2].1, "order.canceled");
}

async fn wait_for(seen: &Seen, count: usize) {
    for _ in 0..200 {
        if seen.lock().unwrap().len() >= count {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!(
        "timed out waiting for {count} jobs: {:?}",
        seen.lock().unwrap()
    );
}

async fn global_count(pool: &Pool, sql: &str) -> i64 {
    pool.conn()
        .query_one_raw(Statement::from_string(backend(pool), sql))
        .await
        .unwrap()
        .unwrap()
        .try_get("", "n")
        .unwrap()
}

#[tokio::test]
async fn schedule_missing_handler_does_not_crash() {
    let (test, db, _ctx) = fixture().await;
    let jobs = Jobs::new(db.clone());
    assert_eq!(jobs.run_once().await.unwrap(), 0);
    let pool = test.db();
    for name in [
        "inventory.expire_reservations",
        "inventory.recount_levels",
        "payments.expire_sessions",
        "payments.flag_stale_operations",
        "orders.finalize_stale_drafts",
        ecom_jobs::PRUNE_OUTBOX,
    ] {
        let sql = format!(
            "SELECT CAST(count(*) AS BIGINT) AS n FROM job_schedules WHERE name = '{name}' AND last_run_at IS NOT NULL AND lease_owner IS NULL"
        );
        assert_eq!(global_count(pool, &sql).await, 1, "{name}");
    }
}

#[tokio::test]
async fn per_store_schedules_visit_every_store_once() {
    let (test, db, ctx) = fixture().await;
    let stores = ecom_db::system::list_store_ids(test.db().conn(), test.db().dialect(), None, 10)
        .await
        .unwrap();
    assert!(stores.contains(&ctx.store_id()));
    let seen = Seen::default();
    let mut a = Jobs::new(db.clone());
    a.handle("inventory.expire_reservations", recorder(&seen));
    let mut b = Jobs::new(db.clone());
    b.handle("inventory.expire_reservations", recorder(&seen));
    let (first, second) = tokio::join!(a.run_once(), b.run_once());
    assert_eq!(first.unwrap() + second.unwrap(), 2);
    assert_eq!(a.run_once().await.unwrap(), 0);
    let mut visited: Vec<Uuid> = seen.lock().unwrap().iter().map(|(s, _)| *s).collect();
    visited.sort();
    assert_eq!(visited, stores);
}

#[tokio::test]
async fn prune_dispatched_rows() {
    let (test, db, ctx) = fixture().await;
    let pool = test.db();
    let old = emit(&db, &ctx, "store.updated").await;
    relay(pool, "a", 10, |_| async { Ok(()) }).await.unwrap();
    update(
        &db,
        &ctx,
        "dispatched_at = now() - interval '8 days'",
        "dispatched_at = datetime('now', '-8 days')",
    )
    .await;
    let recent = emit(&db, &ctx, "store.updated").await;
    relay(pool, "a", 10, |_| async { Ok(()) }).await.unwrap();
    let pending = emit(&db, &ctx, "store.updated").await;

    assert!(ecom_jobs::prune_outbox(pool, 0).await.is_err());
    let mut jobs = Jobs::new(db.clone());
    jobs.handle(ecom_jobs::PRUNE_OUTBOX, |ctx| async move {
        ecom_jobs::prune_outbox(ctx.db.pool(), 7 * 86_400).await?;
        Ok(())
    });
    jobs.run_once().await.unwrap();

    let tx = db.begin_read(&ctx).await.unwrap();
    let sql = pick(
        pool,
        "SELECT id FROM outbox_events WHERE store_id = $1::uuid ORDER BY id",
        "SELECT id FROM outbox_events WHERE store_id = ? ORDER BY id",
    );
    let left: Vec<Uuid> = tx
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            backend(pool),
            sql,
            [uuid(pool, ctx.store_id())],
        ))
        .await
        .unwrap()
        .iter()
        .map(|row| row.try_get("", "id").unwrap())
        .collect();
    tx.commit().await.unwrap();
    assert!(!left.contains(&old));
    assert_eq!(left, [recent, pending]);
    assert_eq!(ecom_jobs::prune_outbox(pool, 7 * 86_400).await.unwrap(), 0);
}

#[tokio::test]
async fn background_workers_retry_failed_jobs() {
    let (test, db, ctx) = fixture().await;
    ecom_jobs::setup(test.owner_url()).await.unwrap();
    let seen = Seen::default();
    let attempts = seen.clone();
    let mut jobs = Jobs::new(db.clone());
    jobs.handle("orders.settle", move |ctx| {
        let mut attempts = attempts.lock().unwrap();
        attempts.push((ctx.tenant().unwrap().store_id(), ctx.name.clone()));
        let result = if attempts.len() == 1 {
            Err(JobError::retry("later"))
        } else {
            Ok(())
        };
        std::future::ready(result)
    });
    let _workers = jobs.start().await.unwrap();
    let mut tx = db.begin(&ctx).await.unwrap();
    tx.enqueue("orders.settle", "{}").await.unwrap();
    tx.commit().await.unwrap();
    wait_for(&seen, 2).await;
}
