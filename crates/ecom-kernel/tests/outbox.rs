use ecom_db::Dialect;
use ecom_kernel::{Db, TenantContext};
use ecom_test_support::{seed_two_stores, test_dialect, TestDb};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use std::time::Duration;

fn require_postgres() -> bool {
    test_dialect() != Dialect::Postgres
}

async fn count_outbox(tx: &ecom_kernel::Tx) -> i64 {
    let store_id = tx.store_id();
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT count(*)::bigint AS n FROM outbox_events WHERE store_id = $1::uuid",
            [store_id.to_string().into()],
        ))
        .await
        .expect("count outbox")
        .expect("count row");
    row.try_get("", "n").expect("n")
}

#[tokio::test]
async fn outbox_commit_persists_event() {
    if require_postgres() {
        return;
    }
    let db = TestDb::new().await;
    let seeded = seed_two_stores(db.db()).await.expect("seed");
    let kernel = Db::new(db.db().clone());
    let ctx = TenantContext::new(seeded.store_a, "system:test");

    let mut listener = sqlx::postgres::PgListener::connect(db.app_url())
        .await
        .expect("listen connect");
    listener.listen("ecom_outbox").await.expect("LISTEN ecom_outbox");

    let mut tx = kernel.begin(&ctx).await.expect("begin");
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "UPDATE stores SET name = $1, updated_at = now() WHERE id = $2::uuid",
            ["Store A updated".into(), seeded.store_a.to_string().into()],
        ))
        .await
        .expect("store update");
    tx.emit("store.updated", r#"{"name":"Store A updated"}"#)
        .await
        .expect("emit");
    tx.commit().await.expect("commit");

    let tx = kernel.begin_read(&ctx).await.expect("read");
    assert_eq!(
        count_outbox(&tx).await,
        1,
        "successful tenant write plus emit must leave one outbox row"
    );
    let store: String = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT store_id::text AS store_id FROM outbox_events WHERE store_id = $1::uuid",
            [seeded.store_a.to_string().into()],
        ))
        .await
        .expect("select outbox")
        .expect("outbox row")
        .try_get("", "store_id")
        .expect("store_id");
    assert_eq!(store, seeded.store_a.to_string());
    tx.commit().await.expect("read commit");

    let notified = tokio::time::timeout(Duration::from_secs(2), listener.recv())
        .await
        .expect("NOTIFY ecom_outbox within 2s")
        .expect("notification");
    assert_eq!(notified.channel(), "ecom_outbox");
}

#[tokio::test]
async fn outbox_rollback_writes_nothing() {
    if require_postgres() {
        return;
    }
    let db = TestDb::new().await;
    let seeded = seed_two_stores(db.db()).await.expect("seed");
    let kernel = Db::new(db.db().clone());
    let ctx = TenantContext::new(seeded.store_a, "system:test");

    let mut tx = kernel.begin(&ctx).await.expect("begin");
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "UPDATE stores SET name = $1, updated_at = now() WHERE id = $2::uuid",
            ["Store A rolled back".into(), seeded.store_a.to_string().into()],
        ))
        .await
        .expect("store update");
    tx.emit("store.updated", r#"{"name":"Store A rolled back"}"#)
        .await
        .expect("emit");
    tx.rollback().await.expect("rollback");

    let tx = kernel.begin_read(&ctx).await.expect("read");
    assert_eq!(
        count_outbox(&tx).await,
        0,
        "forced rollback must leave zero outbox rows"
    );
    let name: String = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT name FROM stores WHERE id = $1::uuid",
            [seeded.store_a.to_string().into()],
        ))
        .await
        .expect("select store")
        .expect("store row")
        .try_get("", "name")
        .expect("name");
    assert_eq!(name, "Store a");
    tx.commit().await.expect("read commit");
}

#[tokio::test]
async fn outbox_events_force_rls() {
    if require_postgres() {
        return;
    }
    let db = TestDb::new().await;
    let row = db
        .db()
        .conn()
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT c.relrowsecurity, c.relforcerowsecurity \
             FROM pg_class c \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = 'public' AND c.relname = 'outbox_events'",
        ))
        .await
        .expect("catalog query")
        .expect("outbox_events table exists");
    let enabled: bool = row.try_get("", "relrowsecurity").expect("relrowsecurity");
    let forced: bool = row
        .try_get("", "relforcerowsecurity")
        .expect("relforcerowsecurity");
    assert!(enabled, "outbox_events must ENABLE ROW LEVEL SECURITY");
    assert!(forced, "outbox_events must FORCE ROW LEVEL SECURITY");
}
