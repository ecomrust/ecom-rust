use ecom_db::Dialect;
use ecom_kernel::{Db, TenantContext};
use ecom_test_support::{seed_two_stores, test_dialect, TestDb};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};

#[tokio::test]
async fn relay_claims_pending_outbox_row() {
    let db = TestDb::new().await;
    ecom_jobs::setup(db.owner_url())
        .await
        .expect("apalis setup on primary db");

    if test_dialect() == Dialect::Postgres {
        let schema: String = db
            .db()
            .conn()
            .query_one_raw(Statement::from_string(
                DatabaseBackend::Postgres,
                "SELECT nspname FROM pg_namespace WHERE nspname = 'apalis'",
            ))
            .await
            .expect("schema query")
            .expect("apalis schema")
            .try_get("", "nspname")
            .expect("nspname");
        assert_eq!(schema, "apalis");
    }

    let seeded = seed_two_stores(db.db()).await.expect("seed");
    let kernel = Db::new(db.db().clone());
    let ctx = TenantContext::new(seeded.store_a, "system:test");
    let mut tx = kernel.begin(&ctx).await.expect("begin");
    tx.emit("store.updated", r#"{"ok":true}"#)
        .await
        .expect("emit");
    tx.commit().await.expect("commit");

    let claimed = ecom_jobs::relay(db.db(), "foundation-relay", 200, |_| async { Ok(()) })
        .await
        .expect("relay");
    assert!(claimed >= 1, "relay must claim the pending outbox row");

    let tx = kernel.begin_read(&ctx).await.expect("read");
    let status: String = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            match test_dialect() {
                Dialect::Postgres => DatabaseBackend::Postgres,
                Dialect::Sqlite => DatabaseBackend::Sqlite,
            },
            match test_dialect() {
                Dialect::Postgres => {
                    "SELECT status FROM outbox_events WHERE store_id = $1::uuid"
                }
                Dialect::Sqlite => "SELECT status FROM outbox_events WHERE store_id = ?",
            },
            [match test_dialect() {
                Dialect::Postgres => seeded.store_a.to_string().into(),
                Dialect::Sqlite => seeded.store_a.as_bytes().to_vec().into(),
            }],
        ))
        .await
        .expect("select status")
        .expect("outbox row")
        .try_get("", "status")
        .expect("status");
    tx.commit().await.expect("commit read");
    assert!(
        status == "claimed" || status == "dispatched",
        "pending row must become claimed or dispatched, got {status}"
    );
}
