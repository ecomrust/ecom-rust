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
