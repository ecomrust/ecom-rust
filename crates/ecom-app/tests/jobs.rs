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

#[tokio::test]
async fn server_handlers_expire_cart_holds() {
    let test = TestDb::new().await;
    let seeded = seed_two_stores(test.db()).await.unwrap();
    let db = Db::new(test.db().clone());
    let ctx = TenantContext::new(seeded.store_a, "system:test");
    let mut tx = db.begin(&ctx).await.unwrap();
    let location = ecom_inventory::ensure_default_location(&mut tx)
        .await
        .unwrap();
    let dialect = tx.dialect();
    let lit = |id: uuid::Uuid| match dialect {
        Dialect::Postgres => format!("'{id}'::uuid"),
        Dialect::Sqlite => format!("x'{}'", id.simple()),
    };
    let now = match dialect {
        Dialect::Postgres => "now()",
        Dialect::Sqlite => "datetime('now')",
    };
    let (store, level) = (lit(seeded.store_a), lit(uuid::Uuid::now_v7()));
    let any = || lit(uuid::Uuid::now_v7());
    tx.conn()
        .execute_unprepared(&format!(
            "INSERT INTO stock_levels (id, store_id, stock_location_id, variant_id, count_on_hand, reserved_count, \
             created_at, updated_at) VALUES ({level}, {store}, {}, {}, 5, 2, {now}, {now})",
            lit(location),
            any()
        ))
        .await
        .unwrap();
    tx.conn()
        .execute_unprepared(&format!(
            "INSERT INTO stock_reservations (id, store_id, stock_level_id, line_item_id, cart_id, quantity, \
             expires_at, created_at, updated_at) VALUES ({}, {store}, {level}, {}, {}, 2, {now}, {now}, {now})",
            any(),
            any(),
            any()
        ))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let kernel = Kernel::new(
        db.clone(),
        Arc::new(Plugins::new(Arc::new(EmptyPluginHost))),
    );
    ecom_app::job_handlers(&kernel, &Config::default().jobs)
        .run_once()
        .await
        .unwrap();
    let tx = db.begin(&ctx).await.unwrap();
    let left = tx
        .conn()
        .execute_unprepared(&format!(
            "DELETE FROM stock_reservations WHERE store_id = {store}"
        ))
        .await
        .unwrap();
    assert_eq!(left.rows_affected(), 0);
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn server_handlers_recount_levels() {
    let test = TestDb::new().await;
    let seeded = seed_two_stores(test.db()).await.unwrap();
    let db = Db::new(test.db().clone());
    let ctx = TenantContext::new(seeded.store_a, "system:test");
    let mut tx = db.begin(&ctx).await.unwrap();
    let location = ecom_inventory::ensure_default_location(&mut tx)
        .await
        .unwrap();
    let dialect = tx.dialect();
    let lit = |id: uuid::Uuid| match dialect {
        Dialect::Postgres => format!("'{id}'::uuid"),
        Dialect::Sqlite => format!("x'{}'", id.simple()),
    };
    let now = match dialect {
        Dialect::Postgres => "now()",
        Dialect::Sqlite => "datetime('now')",
    };
    let store = lit(seeded.store_a);
    tx.conn()
        .execute_unprepared(&format!(
            "INSERT INTO stock_levels (id, store_id, stock_location_id, variant_id, count_on_hand, \
             reserved_count, incoming_count, created_at, updated_at) \
             VALUES ({}, {store}, {}, {}, 5, 3, 4, {now}, {now})",
            lit(uuid::Uuid::now_v7()),
            lit(location),
            lit(uuid::Uuid::now_v7())
        ))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let kernel = Kernel::new(
        db.clone(),
        Arc::new(Plugins::new(Arc::new(EmptyPluginHost))),
    );
    ecom_app::job_handlers(&kernel, &Config::default().jobs)
        .run_once()
        .await
        .unwrap();
    let tx = db.begin(&ctx).await.unwrap();
    let fixed = tx
        .conn()
        .execute_unprepared(&format!(
            "UPDATE stock_levels SET updated_at = updated_at WHERE store_id = {store} \
             AND count_on_hand = 5 AND reserved_count = 0 AND incoming_count = 0"
        ))
        .await
        .unwrap();
    assert_eq!(fixed.rows_affected(), 1);
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn server_handlers_run_payment_schedules() {
    let test = TestDb::new().await;
    let seeded = seed_two_stores(test.db()).await.unwrap();
    let db = Db::new(test.db().clone());
    let ctx = TenantContext::new(seeded.store_a, "system:test");
    let tx = db.begin(&ctx).await.unwrap();
    let dialect = tx.dialect();
    let lit = |id: uuid::Uuid| match dialect {
        Dialect::Postgres => format!("'{id}'::uuid"),
        Dialect::Sqlite => format!("x'{}'", id.simple()),
    };
    let (now, past, money, bytes) = match dialect {
        Dialect::Postgres => ("now()", "now() - interval '20 minutes'", "10", "decode('aa', 'hex')"),
        Dialect::Sqlite => ("datetime('now')", "datetime('now', '-20 minutes')", "100000", "x'aa'"),
    };
    let store = lit(seeded.store_a);
    let id = lit(uuid::Uuid::now_v7());
    for sql in [
        format!("INSERT INTO carts (id, store_id, channel_id, market_id, token_hash, created_at, updated_at) VALUES ({id}, {store}, {id}, {id}, {bytes}, {now}, {now})"),
        format!("INSERT INTO payment_methods (id, store_id, name, provider, created_at, updated_at) VALUES ({id}, {store}, 'Card', 'gateway:card', {now}, {now})"),
        format!("INSERT INTO payment_sessions (id, store_id, cart_id, payment_method_id, amount, currency, capture_immediately, expires_at, created_at, updated_at) VALUES ({id}, {store}, {id}, {id}, {money}, 'USD', TRUE, {past}, {now}, {now})"),
        format!("INSERT INTO orders (id, store_id, channel_id, market_id, token_hash, currency, number, status, total, created_at, updated_at) VALUES ({id}, {store}, {id}, {id}, {bytes}, 'USD', 'R1', 'placed', {money}, {now}, {now})"),
        format!("INSERT INTO payments (id, store_id, order_id, payment_method_id, amount, currency, status, operation, operation_id, operation_started_at, operation_sent_at, created_at, updated_at) VALUES ({id}, {store}, {id}, {id}, {money}, 'USD', 'processing', 'void', {id}, {past}, {past}, {now}, {now})"),
    ] {
        tx.conn().execute_unprepared(&sql).await.unwrap();
    }
    tx.commit().await.unwrap();

    let plugins = Arc::new(Plugins::new(Arc::new(EmptyPluginHost)));
    let ports = ecom_app::commerce_ports(db.clone(), plugins.clone());
    let kernel = Kernel::with_ports(db.clone(), plugins, ports);
    ecom_app::job_handlers(&kernel, &Config::default().jobs).run_once().await.unwrap();

    let tx = db.begin(&ctx).await.unwrap();
    for sql in [
        format!("UPDATE payment_sessions SET status = status WHERE store_id = {store} AND status = 'expired'"),
        format!("UPDATE payments SET status = status WHERE store_id = {store} AND status = 'processing' AND outcome_unknown"),
    ] {
        assert_eq!(tx.conn().execute_unprepared(&sql).await.unwrap().rows_affected(), 1, "{sql}");
    }
    tx.rollback().await.unwrap();
}

/// Records the provider operations jobs send.
#[derive(Default)]
struct Recorder(std::sync::Mutex<Vec<String>>);

#[async_trait::async_trait]
impl ecom_kernel::PluginHost for Recorder {
    fn snapshot(&self) -> ecom_kernel::PluginSnapshot {
        ecom_kernel::PluginSnapshot::default()
    }

    async fn invoke_provider(
        &self,
        _tenant: &TenantContext,
        call: ecom_kernel::ProviderCall,
    ) -> Result<serde_json::Value, ecom_kernel::PluginInvokeError> {
        self.0.lock().unwrap().push(call.operation.clone());
        Ok(match call.operation.as_str() {
            "cancel-session" => serde_json::json!(true),
            _ => serde_json::json!({"outcome": "succeeded", "reference": "re_1"}),
        })
    }
}

#[tokio::test]
async fn server_handlers_run_payment_session_jobs() {
    let test = TestDb::new().await;
    let seeded = seed_two_stores(test.db()).await.unwrap();
    let db = Db::new(test.db().clone());
    let ctx = TenantContext::new(seeded.store_a, "system:test");
    let mut tx = db.begin(&ctx).await.unwrap();
    let dialect = tx.dialect();
    let lit = |id: uuid::Uuid| match dialect {
        Dialect::Postgres => format!("'{id}'::uuid"),
        Dialect::Sqlite => format!("x'{}'", id.simple()),
    };
    let (now, money, bytes) = match dialect {
        Dialect::Postgres => ("now()", "10", "decode('aa', 'hex')"),
        Dialect::Sqlite => ("datetime('now')", "100000", "x'aa'"),
    };
    let store = lit(seeded.store_a);
    let raw = uuid::Uuid::now_v7();
    let id = lit(raw);
    for sql in [
        format!("INSERT INTO carts (id, store_id, channel_id, market_id, token_hash, created_at, updated_at) VALUES ({id}, {store}, {id}, {id}, {bytes}, {now}, {now})"),
        format!("INSERT INTO payment_methods (id, store_id, name, provider, created_at, updated_at) VALUES ({id}, {store}, 'Card', 'gateway:card', {now}, {now})"),
        format!("INSERT INTO payment_sessions (id, store_id, cart_id, payment_method_id, amount, currency, status, external_id, capture_immediately, created_at, updated_at) VALUES ({id}, {store}, {id}, {id}, {money}, 'USD', 'expired', 'cs_1', TRUE, {now}, {now})"),
        format!("INSERT INTO payments (id, store_id, cart_id, payment_method_id, payment_session_id, amount, currency, status, previous_status, provider_reference, unapplied_at, created_at, updated_at) VALUES ({id}, {store}, {id}, {id}, {id}, {money}, 'USD', 'void', 'completed', 'pi_1', {now}, {now}, {now})"),
        format!("INSERT INTO plugin_inbound_webhooks (id, store_id, store_plugin_id, webhook, external_event_id, outcome, created_at, updated_at) VALUES ({id}, {store}, {id}, 'payments', 'evt_1', '{{\"payments\":[{{\"cart_id\":\"{raw}\",\"payment_id\":\"{raw}\"}}]}}', {now}, {now})"),
    ] {
        tx.conn().execute_unprepared(&sql).await.unwrap();
    }
    tx.enqueue(ecom_kernel::ports::CANCEL_SESSION, &serde_json::json!({"session_id": raw}).to_string()).await.unwrap();
    tx.enqueue(ecom_kernel::ports::RETURN_UNAPPLIED, &serde_json::json!({"payment_id": raw}).to_string()).await.unwrap();
    tx.enqueue(ecom_kernel::ports::HANDLE_WEBHOOK, &serde_json::json!({"webhook_id": raw}).to_string()).await.unwrap();
    tx.commit().await.unwrap();

    let recorder = Arc::new(Recorder::default());
    let plugins = Arc::new(Plugins::new(recorder.clone()));
    let ports = ecom_app::commerce_ports(db.clone(), plugins.clone());
    let kernel = Kernel::with_ports(db.clone(), plugins, ports);
    ecom_app::job_handlers(&kernel, &Config::default().jobs).run_once().await.unwrap();

    let mut calls = recorder.0.lock().unwrap().clone();
    calls.sort();
    assert_eq!(calls, ["cancel-session", "refund"]);
    let tx = db.begin(&ctx).await.unwrap();
    for sql in [
        format!("UPDATE refunds SET status = status WHERE store_id = {store} AND status = 'completed'"),
        format!("UPDATE plugin_inbound_webhooks SET status = status WHERE store_id = {store} AND status = 'processed'"),
    ] {
        assert_eq!(tx.conn().execute_unprepared(&sql).await.unwrap().rows_affected(), 1, "{sql}");
    }
    tx.rollback().await.unwrap();
}
