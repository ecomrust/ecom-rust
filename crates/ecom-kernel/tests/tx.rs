use ecom_db::tx::query_outside_tx;
use ecom_kernel::{Db, TenantContext};
use ecom_test_support::{TestDb, seed_two_stores};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};

#[tokio::test]
async fn pool_reuse_does_not_leak_store() {
    let db = TestDb::new().await;
    let seeded = seed_two_stores(db.db()).await.expect("seed two stores");
    let kernel = Db::new(db.db().clone());

    let ctx_a = TenantContext::new(seeded.store_a, "system:test");
    let tx_a = kernel.begin(&ctx_a).await.expect("begin store A");
    let ids_a = tx_a.channel_store_ids().await.expect("channels A");
    assert_eq!(ids_a, vec![seeded.store_a]);
    tx_a.commit().await.expect("commit A");

    let outside = db
        .db()
        .conn()
        .query_one_raw(Statement::from_string(
            match db.db().dialect() {
                ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
                ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
            },
            "SELECT count(*) AS n FROM channels WHERE store_id IS NOT NULL",
        ))
        .await
        .expect("query outside tx");
    let outside_n: i64 = outside.expect("count").try_get("", "n").expect("n");
    if db.db().dialect() == ecom_db::Dialect::Postgres {
        assert_eq!(
            outside_n, 0,
            "pooled connection must not keep app.store_id after commit"
        );
    }

    let ctx_b = TenantContext::new(seeded.store_b, "system:test");
    let tx_b = kernel.begin(&ctx_b).await.expect("begin store B");
    let ids_b = tx_b.channel_store_ids().await.expect("channels B");
    assert_eq!(ids_b, vec![seeded.store_b], "store B must not see store A");
    tx_b.commit().await.expect("commit B");

    let tx_a2 = kernel.begin(&ctx_a).await.expect("begin store A again");
    let ids_a2 = tx_a2.channel_store_ids().await.expect("channels A again");
    assert_eq!(ids_a2, vec![seeded.store_a]);
    tx_a2.rollback().await.expect("rollback A");
}

#[tokio::test]
async fn next_number_increases() {
    let db = TestDb::new().await;
    let seeded = seed_two_stores(db.db()).await.expect("seed two stores");
    let kernel = Db::new(db.db().clone());
    let ctx = TenantContext::new(seeded.store_a, "system:test");
    let mut tx = kernel.begin(&ctx).await.expect("begin");
    let first = tx.next_number("invoice", "INV").await.expect("first");
    let second = tx.next_number("invoice", "INV").await.expect("second");
    tx.commit().await.expect("commit");
    assert_eq!(first, "INV1");
    assert_eq!(second, "INV2");

    let ctx_b = TenantContext::new(seeded.store_b, "system:test");
    let mut tx_b = kernel.begin(&ctx_b).await.expect("begin B");
    let other = tx_b.next_number("invoice", "INV").await.expect("store B");
    tx_b.commit().await.expect("commit B");
    assert_eq!(other, "INV1", "numbers are per store");
}

#[tokio::test]
async fn query_outside_tx_is_guarded_or_empty() {
    let db = TestDb::new().await;
    seed_two_stores(db.db()).await.expect("seed");
    let unscoped = query_outside_tx(
        db.db().conn(),
        db.db().dialect(),
        "SELECT count(*) FROM channels",
    )
    .await;
    assert!(
        unscoped.is_err(),
        "unscoped tenant query outside Tx must fail the development guard"
    );

    if db.db().dialect() == ecom_db::Dialect::Postgres {
        let count: i64 = db
            .db()
            .conn()
            .query_one_raw(Statement::from_string(
                DatabaseBackend::Postgres,
                "SELECT count(*)::bigint AS n FROM channels",
            ))
            .await
            .expect("rls select")
            .expect("row")
            .try_get("", "n")
            .expect("n");
        assert_eq!(count, 0, "missing GUC must match no tenant rows");
    }
}
