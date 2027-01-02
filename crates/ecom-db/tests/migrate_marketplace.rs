use ecom_db::Dialect;
use ecom_test_support::{TestDb, seed_two_stores, test_dialect};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use uuid::Uuid;

fn backend() -> DatabaseBackend {
    match test_dialect() {
        Dialect::Postgres => DatabaseBackend::Postgres,
        Dialect::Sqlite => DatabaseBackend::Sqlite,
    }
}

fn uuid_sql(id: Uuid) -> String {
    match test_dialect() {
        Dialect::Postgres => format!("'{id}'::uuid"),
        Dialect::Sqlite => format!("x'{}'", id.simple()),
    }
}

fn now_sql() -> &'static str {
    match test_dialect() {
        Dialect::Postgres => "now()",
        Dialect::Sqlite => "datetime('now')",
    }
}

fn bytes_sql(hex: &str) -> String {
    match test_dialect() {
        Dialect::Postgres => format!("decode('{hex}', 'hex')"),
        Dialect::Sqlite => format!("x'{hex}'"),
    }
}

async fn scalar_i64(db: &TestDb, sql: &str) -> i64 {
    db.db()
        .conn()
        .query_one_raw(Statement::from_string(backend(), sql.to_string()))
        .await
        .expect("query")
        .expect("row")
        .try_get("", "n")
        .expect("n")
}

async fn table_exists(db: &TestDb, name: &str) -> bool {
    let sql = match test_dialect() {
        Dialect::Postgres => format!(
            "SELECT count(*)::bigint AS n FROM information_schema.tables \
             WHERE table_schema = 'public' AND table_name = '{name}'"
        ),
        Dialect::Sqlite => {
            format!(
                "SELECT count(*) AS n FROM sqlite_master WHERE type = 'table' AND name = '{name}'"
            )
        }
    };
    scalar_i64(db, &sql).await > 0
}

async fn exec_store(db: &TestDb, store: Uuid, sql: &str) -> Result<(), sea_orm::DbErr> {
    let tx = db
        .db()
        .begin_tenant(store, "test", false)
        .await
        .expect("begin tenant");
    let result = tx.conn().execute_unprepared(sql).await.map(|_| ());
    match result {
        Ok(()) => {
            tx.commit().await.expect("commit");
            Ok(())
        }
        Err(err) => {
            let _ = tx.rollback().await;
            Err(err)
        }
    }
}

async fn count_store(db: &TestDb, store: Uuid, table: &str) -> i64 {
    let tx = db
        .db()
        .begin_tenant(store, "test", true)
        .await
        .expect("begin tenant read");
    let sql = format!(
        "SELECT CAST(count(*) AS BIGINT) AS n FROM {table} WHERE store_id = {}",
        uuid_sql(store)
    );
    let n = tx
        .conn()
        .query_one_raw(Statement::from_string(backend(), sql))
        .await
        .expect("count")
        .expect("count row")
        .try_get("", "n")
        .expect("n");
    tx.commit().await.expect("commit count");
    n
}

const MARKETPLACE_TABLES: [&str; 15] = [
    "sellers",
    "seller_translations",
    "seller_requirements",
    "seller_requirement_custom_fields",
    "seller_requirement_submissions",
    "commission_rates",
    "commission_rate_values",
    "commission_rules",
    "commission_rule_products",
    "commission_lines",
    "seller_payouts",
    "seller_transfers",
    "order_groups",
    "payment_splits",
    "product_submissions",
];

#[tokio::test]
async fn migrate_creates_marketplace_tables() {
    let db = TestDb::new().await;
    ecom_db::require_migrated(db.db())
        .await
        .expect("database is migrated");
    for name in MARKETPLACE_TABLES {
        assert!(table_exists(&db, name).await, "{name} must exist");
    }
    if test_dialect() == Dialect::Postgres {
        for table in MARKETPLACE_TABLES {
            let row = db
                .db()
                .conn()
                .query_one_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "SELECT c.relrowsecurity, c.relforcerowsecurity \
                     FROM pg_class c \
                     JOIN pg_namespace n ON n.oid = c.relnamespace \
                     WHERE n.nspname = 'public' AND c.relname = $1",
                    [table.into()],
                ))
                .await
                .expect("rls catalog")
                .unwrap_or_else(|| panic!("{table} exists"));
            let enabled: bool = row.try_get("", "relrowsecurity").expect("relrowsecurity");
            let forced: bool = row
                .try_get("", "relforcerowsecurity")
                .expect("relforcerowsecurity");
            assert!(enabled, "{table} must ENABLE ROW LEVEL SECURITY");
            assert!(forced, "{table} must FORCE ROW LEVEL SECURITY");
        }
    }
}

async fn seed_seller(db: &TestDb, store: Uuid, tag: &str) -> Uuid {
    let seller = Uuid::now_v7();
    let now = now_sql();
    exec_store(
        db,
        store,
        &format!(
            "INSERT INTO sellers (id, store_id, name, slug, created_at, updated_at) \
             VALUES ({}, {}, 'Seller {tag}', 'seller-{tag}', {now}, {now})",
            uuid_sql(seller),
            uuid_sql(store)
        ),
    )
    .await
    .expect("insert seller");
    seller
}

#[tokio::test]
async fn marketplace_rows_stay_in_their_store() {
    let db = TestDb::new().await;
    let stores = seed_two_stores(db.db()).await.expect("seed stores");
    seed_seller(&db, stores.store_a, "a").await;
    seed_seller(&db, stores.store_b, "b").await;

    assert_eq!(count_store(&db, stores.store_a, "sellers").await, 1);
    assert_eq!(count_store(&db, stores.store_b, "sellers").await, 1);

    if test_dialect() == Dialect::Postgres {
        let tx = db
            .db()
            .begin_tenant(stores.store_a, "test", true)
            .await
            .expect("begin store A");
        let foreign: i64 = tx
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "SELECT count(*)::bigint AS n FROM sellers WHERE store_id = $1::uuid",
                [stores.store_b.to_string().into()],
            ))
            .await
            .expect("foreign count")
            .expect("foreign row")
            .try_get("", "n")
            .expect("n");
        assert_eq!(foreign, 0, "store A must not read store B sellers");
        tx.commit().await.expect("commit isolation");
    }
}

#[tokio::test]
async fn product_status_rejects_unknown_values() {
    let db = TestDb::new().await;
    let stores = seed_two_stores(db.db()).await.expect("seed stores");
    let now = now_sql();
    let store = uuid_sql(stores.store_a);
    exec_store(
        &db,
        stores.store_a,
        &format!(
            "INSERT INTO products (id, store_id, name, slug, status, created_at, updated_at) \
             VALUES ({}, {store}, 'Proposed tee', 'proposed-tee', 'proposed', {now}, {now})",
            uuid_sql(Uuid::now_v7())
        ),
    )
    .await
    .expect("proposed is a valid product status");

    let unknown = exec_store(
        &db,
        stores.store_a,
        &format!(
            "INSERT INTO products (id, store_id, name, slug, status, created_at, updated_at) \
             VALUES ({}, {store}, 'Bad tee', 'bad-tee', 'pending', {now}, {now})",
            uuid_sql(Uuid::now_v7())
        ),
    )
    .await;
    assert!(unknown.is_err(), "unknown product status must be rejected");
}

#[tokio::test]
async fn payment_cannot_name_both_order_and_order_group() {
    let db = TestDb::new().await;
    let stores = seed_two_stores(db.db()).await.expect("seed stores");
    let now = now_sql();
    let store = stores.store_a;
    let store_sql = uuid_sql(store);

    let channel: Uuid = {
        let tx = db
            .db()
            .begin_tenant(store, "test", true)
            .await
            .expect("begin");
        let id = tx
            .conn()
            .query_one_raw(Statement::from_string(
                backend(),
                format!("SELECT id FROM channels WHERE store_id = {store_sql}"),
            ))
            .await
            .expect("channel")
            .expect("channel row")
            .try_get("", "id")
            .expect("channel id");
        tx.commit().await.expect("commit");
        id
    };
    let market = Uuid::now_v7();
    exec_store(
        &db,
        store,
        &format!(
            "INSERT INTO markets (id, store_id, name, currency, default_locale, default_country_code, tax_inclusive, is_default, position, created_at, updated_at) \
             VALUES ({}, {store_sql}, 'Market', 'USD', 'en', 'US', {no}, {yes}, 0, {now}, {now})",
            uuid_sql(market),
            no = match test_dialect() {
                Dialect::Postgres => "FALSE",
                Dialect::Sqlite => "0",
            },
            yes = match test_dialect() {
                Dialect::Postgres => "TRUE",
                Dialect::Sqlite => "1",
            },
        ),
    )
    .await
    .expect("insert market");

    let order = Uuid::now_v7();
    let group = Uuid::now_v7();
    let method = Uuid::now_v7();
    exec_store(
        &db,
        store,
        &format!(
            "INSERT INTO orders (id, store_id, channel_id, market_id, token_hash, currency, number, created_at, updated_at) \
             VALUES ({}, {store_sql}, {}, {}, {}, 'USD', 'R1', {now}, {now})",
            uuid_sql(order),
            uuid_sql(channel),
            uuid_sql(market),
            bytes_sql("aabb")
        ),
    )
    .await
    .expect("insert order");
    exec_store(
        &db,
        store,
        &format!(
            "INSERT INTO order_groups (id, store_id, number, currency, token_nonce, token_hash, created_at, updated_at) \
             VALUES ({}, {store_sql}, 'G1', 'USD', {}, {}, {now}, {now})",
            uuid_sql(group),
            bytes_sql("ccdd"),
            bytes_sql("eeff")
        ),
    )
    .await
    .expect("insert order group");
    exec_store(
        &db,
        store,
        &format!(
            "INSERT INTO payment_methods (id, store_id, name, provider, created_at, updated_at) \
             VALUES ({}, {store_sql}, 'Offline', 'payment:offline', {now}, {now})",
            uuid_sql(method)
        ),
    )
    .await
    .expect("insert payment method");

    let amount = match test_dialect() {
        Dialect::Postgres => "10.0000",
        Dialect::Sqlite => "100000",
    };
    let both = exec_store(
        &db,
        store,
        &format!(
            "INSERT INTO payments (id, store_id, order_id, order_group_id, payment_method_id, amount, currency, created_at, updated_at) \
             VALUES ({}, {store_sql}, {}, {}, {}, {amount}, 'USD', {now}, {now})",
            uuid_sql(Uuid::now_v7()),
            uuid_sql(order),
            uuid_sql(group),
            uuid_sql(method)
        ),
    )
    .await;
    assert!(
        both.is_err(),
        "payment must not name both an order and an order group"
    );
}
