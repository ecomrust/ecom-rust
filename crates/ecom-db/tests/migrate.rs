use ecom_db::Dialect;
use ecom_test_support::{TestDb, test_dialect};
use sea_orm::{ConnectionTrait, Database, DatabaseBackend, Statement};

fn backend(dialect: Dialect) -> DatabaseBackend {
    match dialect {
        Dialect::Sqlite => DatabaseBackend::Sqlite,
        Dialect::Postgres => DatabaseBackend::Postgres,
    }
}

fn require_dialect(want: Dialect) -> bool {
    test_dialect() != want
}

#[tokio::test]
async fn migrate_sqlite() {
    if require_dialect(Dialect::Sqlite) {
        return;
    }
    let db = TestDb::new().await;
    ecom_db::require_migrated(db.db())
        .await
        .expect("sqlite database is migrated");
}

#[tokio::test]
async fn migrate_postgres() {
    if require_dialect(Dialect::Postgres) {
        return;
    }
    let db = TestDb::new().await;
    ecom_db::require_migrated(db.db())
        .await
        .expect("postgres database is migrated");
    ecom_db::assert_app_role(db.db())
        .await
        .expect("tests connect as ecom_app");
}

#[tokio::test]
async fn migrate_postgres_requires_system_grant() {
    if require_dialect(Dialect::Postgres) {
        return;
    }
    let password =
        std::env::var("ECOM_TEST_PG_PASSWORD").unwrap_or_else(|_| "local-ecom-test".into());
    let admin_url = std::env::var("ECOM_TEST_PG_ADMIN")
        .unwrap_or_else(|_| format!("postgres://postgres:{password}@127.0.0.1:5432/postgres"));
    let admin = Database::connect(&admin_url)
        .await
        .expect("postgres admin connect");
    admin
        .execute_unprepared("SELECT pg_advisory_lock(8811003)")
        .await
        .expect("lock postgres role bootstrap");
    admin
        .execute_unprepared("REVOKE ecom_system FROM ecom_owner")
        .await
        .expect("revoke system membership");

    let db_name = format!(
        "ecom_grant_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    );
    admin
        .execute_unprepared(&format!("CREATE DATABASE {db_name} OWNER ecom_owner"))
        .await
        .expect("create grant test database");
    let owner_url = format!("postgres://ecom_owner:{password}@127.0.0.1:5432/{db_name}");

    let denied = ecom_db::migrate(&owner_url).await;
    admin
        .execute_unprepared("GRANT ecom_system TO ecom_owner")
        .await
        .expect("restore system membership");
    let err = denied.expect_err("migrate without GRANT ecom_system TO ecom_owner");
    assert!(
        err.to_string().contains("GRANT ecom_system TO ecom_owner"),
        "expected membership error, got {err}"
    );
    ecom_db::migrate(&owner_url)
        .await
        .expect("migrate after GRANT ecom_system TO ecom_owner");

    admin
        .execute_unprepared(&format!("DROP DATABASE IF EXISTS {db_name} WITH (FORCE)"))
        .await
        .expect("drop grant test database");
    admin
        .execute_unprepared("SELECT pg_advisory_unlock(8811003)")
        .await
        .expect("unlock postgres role bootstrap");
    let _ = admin
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT 1",
        ))
        .await;
}

#[tokio::test]
async fn cloned_test_databases_stay_isolated() {
    let first = TestDb::new().await;
    let second = TestDb::new().await;
    ecom_test_support::seed_two_stores(first.db())
        .await
        .expect("seed first database");
    let first_ids =
        ecom_db::system::list_store_ids(first.db().conn(), first.db().dialect(), None, 10)
            .await
            .expect("list first stores");
    let second_ids =
        ecom_db::system::list_store_ids(second.db().conn(), second.db().dialect(), None, 10)
            .await
            .expect("list second stores");
    assert_eq!(first_ids.len(), 2);
    assert!(second_ids.is_empty());
}

#[tokio::test]
async fn list_store_ids_pages_live_stores_without_a_tenant() {
    let db = TestDb::new().await;
    let (conn, dialect) = (db.db().conn(), db.db().dialect());
    let list = |after, limit| ecom_db::system::list_store_ids(conn, dialect, after, limit);
    assert!(list(None, 2).await.unwrap().is_empty());
    let seeded = ecom_test_support::seed_two_stores(db.db()).await.unwrap();
    let mut ids = [seeded.store_a, seeded.store_b];
    ids.sort();
    // None and Some share one prepared statement, so alternate them.
    assert_eq!(list(None, 10).await.unwrap(), ids);
    assert_eq!(list(Some(ids[0]), 10).await.unwrap(), [ids[1]]);
    assert_eq!(list(None, 1).await.unwrap(), [ids[0]]);

    let tx = db.db().begin_tenant(ids[1], "test", false).await.unwrap();
    tx.conn()
        .execute_unprepared(&match dialect {
            Dialect::Postgres => format!(
                "UPDATE stores SET deleted_at = now() WHERE id = '{}'",
                ids[1]
            ),
            Dialect::Sqlite => format!(
                "UPDATE stores SET deleted_at = datetime('now') WHERE id = x'{}'",
                ids[1].simple()
            ),
        })
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(list(None, 10).await.unwrap(), [ids[0]]);
}

/// Old ready checks stored only the migration count and last name.
async fn count_and_name_stamp(db: &ecom_db::Pool) -> String {
    let rows = db
        .conn()
        .query_all_raw(Statement::from_string(
            backend(db.dialect()),
            "SELECT version FROM seaql_migrations ORDER BY version",
        ))
        .await
        .expect("list applied migrations");
    let last = rows
        .last()
        .expect("migrated template")
        .try_get::<String>("", "version")
        .expect("migration version");
    format!("{}-{last}", rows.len())
}

async fn table_exists(db: &ecom_db::Pool, name: &str) -> bool {
    let sql = match db.dialect() {
        Dialect::Sqlite => {
            format!(
                "SELECT 1 AS present FROM sqlite_master WHERE type = 'table' AND name = '{name}'"
            )
        }
        Dialect::Postgres => format!(
            "SELECT 1 AS present FROM information_schema.tables \
             WHERE table_schema = 'public' AND table_name = '{name}'"
        ),
    };
    db.conn()
        .query_one_raw(Statement::from_string(backend(db.dialect()), sql))
        .await
        .expect("lookup table")
        .is_some()
}

#[tokio::test]
async fn changed_migration_rebuilds_the_template() {
    let seed = TestDb::new().await;
    let old_stamp = count_and_name_stamp(seed.db()).await;
    assert_ne!(
        old_stamp,
        ecom_db::migration_stamp(),
        "template stamp must include migration bodies"
    );

    match test_dialect() {
        Dialect::Sqlite => {
            let template = std::env::temp_dir().join(format!(
                "ecom-test-template-{}.sqlite",
                ecom_db::migration_stamp()
            ));
            let lock_path = template.with_extension("lock");
            let lock = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .open(&lock_path)
                .expect("sqlite template lock");
            lock.lock().expect("lock sqlite template");
            let url = format!("sqlite://{}?mode=rwc", template.display());
            let pool = ecom_db::connect(&url).await.expect("open sqlite template");
            pool.conn()
                .execute_unprepared("CREATE TABLE stale_probe (id INTEGER)")
                .await
                .expect("plant stale sqlite table");
            pool.conn()
                .execute_unprepared("PRAGMA wal_checkpoint(TRUNCATE)")
                .await
                .expect("checkpoint stale sqlite template");
            drop(pool);
            std::fs::write(template.with_extension("stamp"), old_stamp.as_bytes())
                .expect("store count-and-name sqlite stamp");
            drop(lock);
        }
        Dialect::Postgres => {
            let admin = Database::connect(&seed.superuser_url())
                .await
                .expect("postgres admin connect");
            admin
                .execute_unprepared("SELECT pg_advisory_lock(8811003)")
                .await
                .expect("lock postgres template");
            let password =
                std::env::var("ECOM_TEST_PG_PASSWORD").unwrap_or_else(|_| "local-ecom-test".into());
            let owner = Database::connect(&format!(
                "postgres://ecom_owner:{password}@127.0.0.1:5432/ecom_test_template"
            ))
            .await
            .expect("connect postgres template");
            owner
                .execute_unprepared("CREATE TABLE stale_probe (id INTEGER)")
                .await
                .expect("plant stale postgres table");
            admin
                .execute_unprepared(&format!(
                    "COMMENT ON DATABASE ecom_test_template IS '{old_stamp}'"
                ))
                .await
                .expect("store count-and-name postgres stamp");
            admin
                .execute_unprepared("SELECT pg_advisory_unlock(8811003)")
                .await
                .expect("unlock postgres template");
        }
    }

    let rebuilt = TestDb::new().await;
    let owner_clone = match test_dialect() {
        Dialect::Sqlite => None,
        Dialect::Postgres => Some(
            ecom_db::connect(rebuilt.owner_url())
                .await
                .expect("connect rebuilt clone as owner"),
        ),
    };
    let clone = owner_clone.as_ref().unwrap_or(rebuilt.db());
    assert!(
        !table_exists(clone, "stale_probe").await,
        "a changed migration must rebuild the template"
    );
    ecom_db::require_migrated(rebuilt.db())
        .await
        .expect("rebuilt clone is migrated");
}
