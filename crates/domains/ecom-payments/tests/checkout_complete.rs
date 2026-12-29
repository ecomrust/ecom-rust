use std::sync::Arc;

use ecom_kernel::plugins::PluginHost;
use ecom_kernel::{Db, PluginSnapshot, Plugins, TenantContext};
use ecom_payments::Payments;
use ecom_test_support::TestDb;
use sea_orm::{ConnectionTrait, Statement};
use uuid::Uuid;

struct ClaimProbe {
    saw_processing: std::sync::Mutex<bool>,
}

#[async_trait::async_trait]
impl PluginHost for ClaimProbe {
    fn snapshot(&self) -> PluginSnapshot {
        PluginSnapshot::default()
    }

    async fn invoke_payment_provider(
        &self,
        _provider: &str,
        _operation: &str,
        _input: &str,
    ) -> Result<String, ecom_kernel::PluginInvokeError> {
        // SQLite test pools hold one connection, so the probe reads the claim flag
        // set after the claim commit rather than opening a second transaction.
        *self.saw_processing.lock().expect("lock") =
            ecom_payments::CLAIM_COMMITTED_BEFORE_INVOKE.load(std::sync::atomic::Ordering::SeqCst);
        Ok(r#"{"outcome":"succeeded","reference":"offline-test"}"#.into())
    }
}

struct DeclineProbe;

#[async_trait::async_trait]
impl PluginHost for DeclineProbe {
    fn snapshot(&self) -> PluginSnapshot {
        PluginSnapshot::default()
    }

    async fn invoke_payment_provider(
        &self,
        _provider: &str,
        _operation: &str,
        _input: &str,
    ) -> Result<String, ecom_kernel::PluginInvokeError> {
        Ok(r#"{"outcome":"failed"}"#.into())
    }
}

async fn cart_payment(email: &str) -> (TestDb, Db, TenantContext, Uuid) {
    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = ecom_identity::AuthKeys::generate().expect("keys");
    let token = ecom_identity::issue_setup_token(&db, &keys)
        .await
        .expect("issue");
    let setup = ecom_identity::consume_setup(
        &db,
        &keys,
        ecom_identity::SetupInput {
            setup_token: token,
            email: email.into(),
            password: "correct-horse".into(),
            first_name: "Claim".into(),
            last_name: "First".into(),
            store_name: "Claim Shop".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let ctx = TenantContext::new(setup.store_id, "test");
    let mut tx = db.begin(&ctx).await.expect("begin");
    let method = payment_method(&tx).await;
    let cart_id = Uuid::now_v7();
    insert_cart_payment(&mut tx, cart_id, method).await;
    tx.commit().await.expect("commit");
    (test_db, db, ctx, cart_id)
}

#[tokio::test]
async fn declined_payment_stays_failed() {
    let (_test_db, db, ctx, cart_id) = cart_payment("decline@example.com").await;
    let payments = Payments::new(db.clone(), Arc::new(Plugins::new(Arc::new(DeclineProbe))));
    let mut pay_tx = db.begin(&ctx).await.expect("begin");
    let err = ecom_kernel::ports::PaymentPort::process(&payments, &mut pay_tx, cart_id)
        .await
        .expect_err("decline");
    let _ = pay_tx.rollback().await;
    assert_eq!(err.code, "payment_failed");

    // A later process of the declined payment does not charge again.
    let probe = Arc::new(ClaimProbe {
        saw_processing: std::sync::Mutex::new(false),
    });
    let payments = Payments::new(db.clone(), Arc::new(Plugins::new(probe.clone())));
    ecom_payments::CLAIM_COMMITTED_BEFORE_INVOKE.store(true, std::sync::atomic::Ordering::SeqCst);
    let mut pay_tx = db.begin(&ctx).await.expect("begin");
    let err = ecom_kernel::ports::PaymentPort::process(&payments, &mut pay_tx, cart_id)
        .await
        .expect_err("still declined");
    let _ = pay_tx.rollback().await;
    assert_eq!(err.code, "payment_failed");
    assert!(!*probe.saw_processing.lock().expect("lock"));
}

#[tokio::test]
async fn claim_is_committed_before_provider_invoke() {
    let (_test_db, db, ctx, cart_id) = cart_payment("claim@example.com").await;
    ecom_payments::CLAIM_COMMITTED_BEFORE_INVOKE.store(false, std::sync::atomic::Ordering::SeqCst);
    let probe = Arc::new(ClaimProbe {
        saw_processing: std::sync::Mutex::new(false),
    });
    let payments = Payments::new(db.clone(), Arc::new(Plugins::new(probe.clone())));
    let mut pay_tx = db.begin(&ctx).await.expect("begin");
    let outcome = ecom_kernel::ports::PaymentPort::process(&payments, &mut pay_tx, cart_id)
        .await
        .expect("process");
    let _ = pay_tx.rollback().await;
    assert_eq!(outcome.status, "pending");
    assert!(*probe.saw_processing.lock().expect("lock"));
}

async fn payment_method(tx: &ecom_kernel::Tx) -> Uuid {
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT id FROM payment_methods WHERE store_id = $1::uuid LIMIT 1"
        }
        ecom_db::Dialect::Sqlite => "SELECT id FROM payment_methods WHERE store_id = ? LIMIT 1",
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            match tx.dialect() {
                ecom_db::Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
                ecom_db::Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
            },
            sql,
            [match tx.dialect() {
                ecom_db::Dialect::Postgres => tx.store_id().to_string().into(),
                ecom_db::Dialect::Sqlite => tx.store_id().as_bytes().to_vec().into(),
            }],
        ))
        .await
        .expect("method")
        .expect("row");
    parse_id(&row)
}

async fn insert_cart_payment(tx: &mut ecom_kernel::Tx, cart_id: Uuid, method: Uuid) {
    let channel = lookup(tx, "channels").await;
    let market = lookup(tx, "markets").await;
    let cart_sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "INSERT INTO carts (id, store_id, channel_id, market_id, token_hash, currency, total, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3::uuid, $4::uuid, decode('aa', 'hex'), 'USD', 10, now(), now())"
        }
        ecom_db::Dialect::Sqlite => {
            "INSERT INTO carts (id, store_id, channel_id, market_id, token_hash, currency, total, created_at, updated_at) \
             VALUES (?, ?, ?, ?, X'aa', 'USD', 100000, datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            match tx.dialect() {
                ecom_db::Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
                ecom_db::Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
            },
            cart_sql,
            [
                uuid_val(tx, cart_id),
                uuid_val(tx, tx.store_id()),
                uuid_val(tx, channel),
                uuid_val(tx, market),
            ],
        ))
        .await
        .expect("cart");
    let pay_sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "INSERT INTO payments (id, store_id, cart_id, payment_method_id, amount, currency, status, metadata, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3::uuid, $4::uuid, 10, 'USD', 'checkout', '{}'::jsonb, now(), now())"
        }
        ecom_db::Dialect::Sqlite => {
            "INSERT INTO payments (id, store_id, cart_id, payment_method_id, amount, currency, status, metadata, created_at, updated_at) \
             VALUES (?, ?, ?, ?, 100000, 'USD', 'checkout', '{}', datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            match tx.dialect() {
                ecom_db::Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
                ecom_db::Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
            },
            pay_sql,
            [
                uuid_val(tx, Uuid::now_v7()),
                uuid_val(tx, tx.store_id()),
                uuid_val(tx, cart_id),
                uuid_val(tx, method),
            ],
        ))
        .await
        .expect("payment");
}

async fn lookup(tx: &ecom_kernel::Tx, table: &str) -> Uuid {
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => format!("SELECT id FROM {table} WHERE store_id = $1::uuid LIMIT 1"),
        ecom_db::Dialect::Sqlite => format!("SELECT id FROM {table} WHERE store_id = ? LIMIT 1"),
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            match tx.dialect() {
                ecom_db::Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
                ecom_db::Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
            },
            sql,
            [match tx.dialect() {
                ecom_db::Dialect::Postgres => tx.store_id().to_string().into(),
                ecom_db::Dialect::Sqlite => tx.store_id().as_bytes().to_vec().into(),
            }],
        ))
        .await
        .expect("lookup")
        .expect("row");
    parse_id(&row)
}

fn uuid_val(tx: &ecom_kernel::Tx, id: Uuid) -> sea_orm::Value {
    match tx.dialect() {
        ecom_db::Dialect::Postgres => id.to_string().into(),
        ecom_db::Dialect::Sqlite => id.as_bytes().to_vec().into(),
    }
}

fn parse_id(row: &sea_orm::QueryResult) -> Uuid {
    if let Ok(id) = row.try_get::<Uuid>("", "id") {
        return id;
    }
    if let Ok(raw) = row.try_get::<String>("", "id") {
        return Uuid::parse_str(&raw).unwrap();
    }
    let bytes: Vec<u8> = row.try_get("", "id").unwrap();
    Uuid::from_slice(&bytes).unwrap()
}
