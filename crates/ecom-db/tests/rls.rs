use ecom_db::Dialect;
use ecom_test_support::{TestDb, test_dialect};
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, Statement, TransactionTrait};

fn require_postgres() -> bool {
    test_dialect() != Dialect::Postgres
}

async fn new_uuid(conn: &DatabaseConnection) -> String {
    conn.query_one_raw(Statement::from_string(
        DatabaseBackend::Postgres,
        "SELECT gen_random_uuid()::text AS id",
    ))
    .await
    .expect("uuid")
    .expect("uuid row")
    .try_get("", "id")
    .expect("id")
}

async fn seed_store_channel(conn: &DatabaseConnection, store_id: &str, code: &str) {
    let txn = conn.begin().await.expect("begin seed");
    txn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "SELECT set_config('app.store_id', $1, true)",
        [store_id.into()],
    ))
    .await
    .expect("set store");
    txn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "INSERT INTO stores (id, name, code, content_locale, settings, lock_version, created_at, updated_at) \
         VALUES ($1::uuid, $2, $3, 'en', '{}'::jsonb, 0, now(), now())",
        [store_id.into(), format!("Store {code}").into(), code.into()],
    ))
    .await
    .expect("insert store");
    let channel_id = new_uuid(conn).await;
    txn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "INSERT INTO channels (id, store_id, name, code, kind, active, is_default, settings, created_at, updated_at) \
         VALUES ($1::uuid, $2::uuid, $3, $4, 'retail', true, true, '{}'::jsonb, now(), now())",
        [
            channel_id.into(),
            store_id.into(),
            format!("Channel {code}").into(),
            format!("ch-{code}").into(),
        ],
    ))
    .await
    .expect("insert channel");
    txn.commit().await.expect("commit seed");
}

#[tokio::test]
async fn force_rls_on_channels() {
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
             WHERE n.nspname = 'public' AND c.relname = 'channels'",
        ))
        .await
        .expect("catalog query");
    let row = row.expect("channels table exists");
    let enabled: bool = row.try_get("", "relrowsecurity").expect("relrowsecurity");
    let forced: bool = row
        .try_get("", "relforcerowsecurity")
        .expect("relforcerowsecurity");
    assert!(enabled, "channels must ENABLE ROW LEVEL SECURITY");
    assert!(forced, "channels must FORCE ROW LEVEL SECURITY");
}

#[tokio::test]
async fn tenant_unique_indexes_start_with_store_id() {
    if require_postgres() {
        return;
    }
    let db = TestDb::new().await;
    let rows = db
        .db()
        .conn()
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT t.relname AS table_name, i.relname AS index_name, a.attname AS first_col \
             FROM pg_index x \
             JOIN pg_class t ON t.oid = x.indrelid \
             JOIN pg_class i ON i.oid = x.indexrelid \
             JOIN pg_namespace n ON n.oid = t.relnamespace \
             JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = x.indkey[0] \
             WHERE n.nspname = 'public' AND x.indisunique \
               AND t.relname IN ('channels', 'markets')",
        ))
        .await
        .expect("index catalog");
    assert!(!rows.is_empty(), "tenant tables must have unique indexes");
    for row in rows {
        let table: String = row.try_get("", "table_name").unwrap();
        let index: String = row.try_get("", "index_name").unwrap();
        let first: String = row.try_get("", "first_col").unwrap();
        assert_eq!(
            first, "store_id",
            "unique index {index} on {table} must start with store_id"
        );
    }
}

#[tokio::test]
async fn missing_store_id_returns_no_channel_rows() {
    if require_postgres() {
        return;
    }
    let db = TestDb::new().await;
    let store_a = new_uuid(db.db().conn()).await;
    let store_b = new_uuid(db.db().conn()).await;
    seed_store_channel(db.db().conn(), &store_a, "a").await;
    seed_store_channel(db.db().conn(), &store_b, "b").await;
    let count: i64 = db
        .db()
        .conn()
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT count(*)::bigint AS n FROM channels",
        ))
        .await
        .expect("select channels")
        .expect("count row")
        .try_get("", "n")
        .expect("n");
    assert_eq!(count, 0, "missing app.store_id must match no tenant rows");
}

#[tokio::test]
async fn cross_store_select_returns_zero() {
    if require_postgres() {
        return;
    }
    let db = TestDb::new().await;
    let store_a = new_uuid(db.db().conn()).await;
    let store_b = new_uuid(db.db().conn()).await;
    seed_store_channel(db.db().conn(), &store_a, "a").await;
    seed_store_channel(db.db().conn(), &store_b, "b").await;
    let txn = db.db().conn().begin().await.expect("begin");
    txn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "SELECT set_config('app.store_id', $1, true)",
        [store_a.into()],
    ))
    .await
    .expect("set store A");
    let foreign: i64 = txn
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT count(*)::bigint AS n FROM channels WHERE store_id = $1::uuid",
            [store_b.into()],
        ))
        .await
        .expect("cross-store select")
        .expect("count row")
        .try_get("", "n")
        .expect("n");
    txn.commit().await.expect("commit");
    assert_eq!(foreign, 0, "store A must not read store B channel rows");
}
