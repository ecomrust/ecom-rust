use std::sync::Arc;
use std::time::Duration;

use ecom_app::{Config, JobsConfig, start_jobs};
use ecom_db::Dialect;
use ecom_kernel::{Db, EmptyPluginHost, Kernel, Plugins, TenantContext};
use ecom_test_support::{TestDb, seed_two_stores};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};

async fn status(db: &Db, ctx: &TenantContext) -> String {
    let tx = db.begin_read(ctx).await.unwrap();
    let statement = match tx.dialect() {
        Dialect::Postgres => Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT status FROM outbox_events WHERE store_id = $1::uuid",
            [ctx.store_id().to_string().into()],
        ),
        Dialect::Sqlite => Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "SELECT status FROM outbox_events WHERE store_id = ?",
            [ctx.store_id().as_bytes().to_vec().into()],
        ),
    };
    let row = tx.conn().query_one_raw(statement).await.unwrap().unwrap();
    tx.commit().await.unwrap();
    row.try_get("", "status").unwrap()
}

#[tokio::test]
async fn enabled_jobs_relay_outbox_rows() {
    let test = TestDb::new().await;
    ecom_jobs::setup(test.owner_url()).await.unwrap();
    let seeded = seed_two_stores(test.db()).await.unwrap();
    let db = Db::new(test.db().clone());
    let ctx = TenantContext::new(seeded.store_a, "system:test");
    let mut tx = db.begin(&ctx).await.unwrap();
    tx.emit("store.updated", "{}").await.unwrap();
    tx.commit().await.unwrap();
    let kernel = Kernel::new(
        db.clone(),
        Arc::new(Plugins::new(Arc::new(EmptyPluginHost))),
    );

    let on = Config::default().jobs;
    assert!(on.enabled);
    let off = JobsConfig {
        enabled: false,
        ..on.clone()
    };
    assert!(start_jobs(&off, &kernel).await.unwrap().is_none());
    assert_eq!(status(&db, &ctx).await, "pending");

    let workers = start_jobs(&on, &kernel).await.unwrap();
    assert!(workers.is_some());
    for _ in 0..100 {
        if status(&db, &ctx).await == "dispatched" {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("relay did not dispatch the outbox row");
}

#[tokio::test]
async fn server_handlers_run_schedules_without_feature_jobs() {
    let test = TestDb::new().await;
    seed_two_stores(test.db()).await.unwrap();
    let db = Db::new(test.db().clone());
    let kernel = Kernel::new(db, Arc::new(Plugins::new(Arc::new(EmptyPluginHost))));
    let config = Config::default().jobs;
    assert_eq!(config.outbox_retention_days, 7);
    let jobs = ecom_app::job_handlers(&kernel, &config);
    assert!(jobs.run_once().await.unwrap() >= 1);
}
