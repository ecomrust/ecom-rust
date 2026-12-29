use ecom_db::Dialect;
use ecom_db::migrations::Migrator;
use ecom_test_support::{TestDb, test_dialect};
use sea_orm::{ConnectionTrait, Database, DatabaseBackend, Statement};
use sea_orm_migration::MigratorTrait;
use uuid::Uuid;

/// Migrations through the first commerce slice.
const FIRST_SLICE: u32 = 12;

fn literal(dialect: Dialect, id: Uuid) -> String {
    match dialect {
        Dialect::Postgres => format!("'{id}'::uuid"),
        Dialect::Sqlite => format!("x'{}'", id.simple()),
    }
}

async fn count(conn: &impl ConnectionTrait, dialect: Dialect, sql: &str) -> i64 {
    let backend = match dialect {
        Dialect::Postgres => DatabaseBackend::Postgres,
        Dialect::Sqlite => DatabaseBackend::Sqlite,
    };
    conn.query_one_raw(Statement::from_string(backend, sql))
        .await
        .unwrap()
        .unwrap()
        .try_get("", "n")
        .unwrap()
}

#[tokio::test]
async fn upgrade_keeps_first_slice_rows() {
    let dialect = test_dialect();
    let suffix = Uuid::now_v7().simple().to_string();
    let sqlite_path = std::env::temp_dir().join(format!("ecom-upgrade-{suffix}.sqlite"));
    let db_name = format!("ecom_upgrade_{suffix}");
    let mut admin = None;
    let url = match dialect {
        Dialect::Sqlite => format!("sqlite://{}?mode=rwc", sqlite_path.display()),
        Dialect::Postgres => {
            // TestDb ensures the cluster roles exist.
            let roles = TestDb::new().await;
            let conn = Database::connect(roles.superuser_url()).await.unwrap();
            conn.execute_unprepared(&format!("CREATE DATABASE {db_name} OWNER ecom_owner"))
                .await
                .unwrap();
            admin = Some(conn);
            let owner = roles.owner_url();
            format!("{}/{db_name}", owner.rsplit_once('/').unwrap().0)
        }
    };

    let pool = ecom_db::connect(&url).await.unwrap();
    Migrator::up(pool.conn(), Some(FIRST_SLICE)).await.unwrap();

    let (now, bytes) = match dialect {
        Dialect::Postgres => ("now()", "decode('aa', 'hex')"),
        Dialect::Sqlite => ("datetime('now')", "x'aa'"),
    };
    let store_id = Uuid::now_v7();
    let [store, channel, market, product, cart, order] = [
        store_id,
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    ]
    .map(|id| literal(dialect, id));
    let tx = pool.begin_tenant(store_id, "test", false).await.unwrap();
    for sql in [
        format!(
            "INSERT INTO stores (id, name, code, content_locale, created_at, updated_at) \
             VALUES ({store}, 'S', 's', 'en', {now}, {now})"
        ),
        format!(
            "INSERT INTO channels (id, store_id, name, code, kind, created_at, updated_at) \
             VALUES ({channel}, {store}, 'C', 'c', 'retail', {now}, {now})"
        ),
        format!(
            "INSERT INTO markets (id, store_id, name, currency, default_locale, default_country_code, created_at, updated_at) \
             VALUES ({market}, {store}, 'M', 'USD', 'en', 'US', {now}, {now})"
        ),
        format!(
            "INSERT INTO products (id, store_id, name, slug, status, created_at, updated_at) \
             VALUES ({product}, {store}, 'Tee', 'tee', 'active', {now}, {now})"
        ),
        format!(
            "INSERT INTO carts (id, store_id, channel_id, market_id, token_hash, created_at, updated_at) \
             VALUES ({cart}, {store}, {channel}, {market}, {bytes}, {now}, {now})"
        ),
        format!(
            "INSERT INTO orders (id, store_id, channel_id, market_id, token_hash, currency, number, cart_id, created_at, updated_at) \
             VALUES ({order}, {store}, {channel}, {market}, {bytes}, 'USD', 'R1', {cart}, {now}, {now})"
        ),
    ] {
        tx.conn().execute_unprepared(&sql).await.unwrap();
    }
    tx.commit().await.unwrap();

    ecom_db::migrate(&url).await.unwrap();
    ecom_db::require_migrated(&pool).await.unwrap();

    let tx = pool.begin_tenant(store_id, "test", true).await.unwrap();
    for (table, id) in [("products", &product), ("carts", &cart), ("orders", &order)] {
        let sql = format!(
            "SELECT CAST(count(*) AS BIGINT) AS n FROM {table} WHERE store_id = {store} AND id = {id}"
        );
        assert_eq!(count(tx.conn(), dialect, &sql).await, 1, "{table} row kept");
    }
    tx.commit().await.unwrap();
    for table in ["event_deliveries", "job_schedules", "job_dedupes"] {
        let sql = format!("SELECT CAST(count(*) AS BIGINT) AS n FROM {table}");
        assert_eq!(count(pool.conn(), dialect, &sql).await, 0);
    }

    match admin {
        Some(admin) => {
            admin
                .execute_unprepared(&format!("DROP DATABASE IF EXISTS {db_name} WITH (FORCE)"))
                .await
                .unwrap();
        }
        None => {
            for ext in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(format!("{}{ext}", sqlite_path.display()));
            }
        }
    }
}

#[tokio::test]
async fn upgrade_backfills_customer_currency_and_totals() {
    let dialect = test_dialect();
    let suffix = Uuid::now_v7().simple().to_string();
    let sqlite_path = std::env::temp_dir().join(format!("ecom-backfill-{suffix}.sqlite"));
    let db_name = format!("ecom_backfill_{suffix}");
    let mut admin = None;
    let url = match dialect {
        Dialect::Sqlite => format!("sqlite://{}?mode=rwc", sqlite_path.display()),
        Dialect::Postgres => {
            let roles = TestDb::new().await;
            let conn = Database::connect(roles.superuser_url()).await.unwrap();
            conn.execute_unprepared(&format!("CREATE DATABASE {db_name} OWNER ecom_owner")).await.unwrap();
            admin = Some(conn);
            format!("{}/{db_name}", roles.owner_url().rsplit_once('/').unwrap().0)
        }
    };
    let pool = ecom_db::connect(&url).await.unwrap();
    let before = Migrator::migrations()
        .iter()
        .position(|m| m.name() == "m20261229_000082_customer_totals_backfill")
        .unwrap();
    Migrator::up(pool.conn(), Some(before as u32)).await.unwrap();

    let (now, bytes, money) = match dialect {
        Dialect::Postgres => ("now()", "decode('aa', 'hex')", "1500"),
        Dialect::Sqlite => ("datetime('now')", "x'aa'", "15000000"),
    };
    let store_id = Uuid::now_v7();
    let [store, channel, market, buyer, idle] = [store_id, Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7()]
        .map(|id| literal(dialect, id));
    let tx = pool.begin_tenant(store_id, "test", false).await.unwrap();
    let mut rows = vec![
        format!("INSERT INTO stores (id, name, code, content_locale, created_at, updated_at) VALUES ({store}, 'S', 's', 'en', {now}, {now})"),
        format!("INSERT INTO channels (id, store_id, name, code, kind, created_at, updated_at) VALUES ({channel}, {store}, 'C', 'c', 'retail', {now}, {now})"),
        format!("INSERT INTO markets (id, store_id, name, currency, default_locale, default_country_code, created_at, updated_at) VALUES ({market}, {store}, 'M', 'JPY', 'en', 'JP', {now}, {now})"),
        format!("INSERT INTO customers (id, store_id, email, total_spent_currency, created_at, updated_at) VALUES ({buyer}, {store}, 'b@example.com', 'USD', {now}, {now})"),
        format!("INSERT INTO customers (id, store_id, email, total_spent_currency, created_at, updated_at) VALUES ({idle}, {store}, 'i@example.com', 'USD', {now}, {now})"),
    ];
    for (n, (status, currency)) in [("placed", "JPY"), ("placed", "JPY"), ("placed", "USD"), ("canceled", "JPY"), ("draft", "JPY")].into_iter().enumerate() {
        let order = literal(dialect, Uuid::now_v7());
        rows.push(format!(
            "INSERT INTO orders (id, store_id, channel_id, market_id, token_hash, currency, number, status, customer_id, total, completed_at, created_at, updated_at) \
             VALUES ({order}, {store}, {channel}, {market}, {bytes}, '{currency}', 'R{n}', '{status}', {buyer}, {money}, {now}, {now}, {now})"
        ));
    }
    for sql in rows {
        tx.conn().execute_unprepared(&sql).await.unwrap();
    }
    tx.commit().await.unwrap();

    ecom_db::migrate(&url).await.unwrap();

    let tx = pool.begin_tenant(store_id, "test", true).await.unwrap();
    let spent = match dialect {
        Dialect::Postgres => "3000",
        Dialect::Sqlite => "30000000",
    };
    let filled = format!(
        "SELECT CAST(count(*) AS BIGINT) AS n FROM customers WHERE store_id = {store} AND id = {buyer} \
         AND total_spent_currency = 'JPY' AND orders_count = 3 AND total_spent = {spent} AND last_order_completed_at IS NOT NULL"
    );
    assert_eq!(count(tx.conn(), dialect, &filled).await, 1);
    let empty = format!(
        "SELECT CAST(count(*) AS BIGINT) AS n FROM customers WHERE store_id = {store} AND id = {idle} \
         AND total_spent_currency = 'JPY' AND orders_count = 0 AND total_spent = 0 AND last_order_completed_at IS NULL"
    );
    assert_eq!(count(tx.conn(), dialect, &empty).await, 1);
    tx.commit().await.unwrap();

    match admin {
        Some(admin) => {
            let forced = "SELECT count(*) AS n FROM pg_class WHERE relname IN ('customers', 'markets', 'orders') AND relforcerowsecurity";
            assert_eq!(count(pool.conn(), dialect, forced).await, 3);
            admin.execute_unprepared(&format!("DROP DATABASE IF EXISTS {db_name} WITH (FORCE)")).await.unwrap();
        }
        None => {
            for ext in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(format!("{}{ext}", sqlite_path.display()));
            }
        }
    }
}
