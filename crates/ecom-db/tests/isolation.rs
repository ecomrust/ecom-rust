use ecom_db::Dialect;
use ecom_test_support::{TestDb, seed_two_stores, test_dialect};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement, TransactionTrait};
use uuid::Uuid;

const TENANT_TABLES: [&str; 5] = [
    "channels",
    "markets",
    "outbox_events",
    "carts",
    "idempotency_keys",
];

fn require_postgres_isolation() {
    assert_eq!(
        test_dialect(),
        Dialect::Postgres,
        "isolation tests require PostgreSQL and refuse SQLite"
    );
}

async fn count_sql(conn: &impl ConnectionTrait, sql: &str, store: Option<Uuid>) -> i64 {
    let stmt = match store {
        Some(store) => Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            sql,
            [store.to_string().into()],
        ),
        None => Statement::from_string(DatabaseBackend::Postgres, sql),
    };
    conn.query_one_raw(stmt)
        .await
        .expect("count query")
        .expect("count row")
        .try_get("", "n")
        .expect("n")
}

async fn seed_store_rows(db: &TestDb, store_id: Uuid, tag: &str) {
    let txn = db.db().conn().begin().await.expect("begin seed");
    txn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "SELECT set_config('app.store_id', $1, true)",
        [store_id.to_string().into()],
    ))
    .await
    .expect("set store for seed");

    let channel_id: Uuid = txn
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT id FROM channels WHERE store_id = $1::uuid",
            [store_id.to_string().into()],
        ))
        .await
        .expect("channel lookup")
        .expect("seeded channel")
        .try_get("", "id")
        .expect("channel id");

    let market_id = Uuid::now_v7();
    txn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "INSERT INTO markets (id, store_id, name, currency, default_locale, default_country_code, \
         tax_inclusive, is_default, position, created_at, updated_at) \
         VALUES ($1::uuid, $2::uuid, $3, 'USD', 'en', 'US', false, true, 0, now(), now())",
        [
            market_id.to_string().into(),
            store_id.to_string().into(),
            format!("Market {tag}").into(),
        ],
    ))
    .await
    .expect("insert market");

    txn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "INSERT INTO outbox_events (store_id, id, name, payload, actor) \
         VALUES ($1::uuid, $2::uuid, 'isolation.probe', '{}'::jsonb, '{}'::jsonb)",
        [
            store_id.to_string().into(),
            Uuid::now_v7().to_string().into(),
        ],
    ))
    .await
    .expect("insert outbox event");

    txn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "INSERT INTO carts (id, store_id, channel_id, market_id, token_hash, created_at, updated_at) \
         VALUES ($1::uuid, $2::uuid, $3::uuid, $4::uuid, decode($5, 'hex'), now(), now())",
        [
            Uuid::now_v7().to_string().into(),
            store_id.to_string().into(),
            channel_id.to_string().into(),
            market_id.to_string().into(),
            format!("{tag}{tag}").into(),
        ],
    ))
    .await
    .expect("insert cart");

    txn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "INSERT INTO idempotency_keys (id, store_id, surface, caller_hash, key, fingerprint, \
         lease_expires_at, expires_at, created_at, updated_at) \
         VALUES ($1::uuid, $2::uuid, 'store', decode('aa', 'hex'), $3, decode('bb', 'hex'), \
         now() + interval '1 hour', now() + interval '1 day', now(), now())",
        [
            Uuid::now_v7().to_string().into(),
            store_id.to_string().into(),
            format!("idem-{tag}").into(),
        ],
    ))
    .await
    .expect("insert idempotency key");

    txn.commit().await.expect("commit seed");
}

#[tokio::test]
async fn cross_store_raw_sql_returns_zero() {
    require_postgres_isolation();
    let db = TestDb::new().await;
    ecom_db::assert_app_role(db.db())
        .await
        .expect("isolation connects as ecom_app");

    let version: String = db
        .db()
        .conn()
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SHOW server_version",
        ))
        .await
        .expect("server version")
        .expect("version row")
        .try_get("", "server_version")
        .expect("server_version");
    assert!(
        version.starts_with("18"),
        "isolation requires PostgreSQL 18, got {version}"
    );

    let current_user: String = db
        .db()
        .conn()
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT current_user AS current_user",
        ))
        .await
        .expect("current user")
        .expect("user row")
        .try_get("", "current_user")
        .expect("current_user");
    assert_eq!(current_user, "ecom_app");

    let seeded = seed_two_stores(db.db()).await.expect("seed two stores");
    seed_store_rows(&db, seeded.store_a, "a").await;
    seed_store_rows(&db, seeded.store_b, "b").await;

    for table in TENANT_TABLES {
        let missing = count_sql(
            db.db().conn(),
            &format!("SELECT count(*)::bigint AS n FROM {table}"),
            None,
        )
        .await;
        assert_eq!(
            missing, 0,
            "missing app.store_id must return no {table} rows"
        );
    }

    let txn = db.db().conn().begin().await.expect("begin isolation");
    txn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "SELECT set_config('app.store_id', $1, true)",
        [seeded.store_a.to_string().into()],
    ))
    .await
    .expect("set store A");

    for table in TENANT_TABLES {
        let own = count_sql(
            &txn,
            &format!("SELECT count(*)::bigint AS n FROM {table} WHERE store_id = $1::uuid"),
            Some(seeded.store_a),
        )
        .await;
        assert!(own >= 1, "store A must see its own {table} rows");

        let foreign = count_sql(
            &txn,
            &format!("SELECT count(*)::bigint AS n FROM {table} WHERE store_id = $1::uuid"),
            Some(seeded.store_b),
        )
        .await;
        assert_eq!(
            foreign, 0,
            "store A raw SQL must not read store B {table} rows"
        );

        let visible = count_sql(
            &txn,
            &format!("SELECT count(*)::bigint AS n FROM {table}"),
            None,
        )
        .await;
        assert_eq!(visible, own, "store A must see only its own {table} rows");
    }

    txn.commit().await.expect("commit isolation");
}
