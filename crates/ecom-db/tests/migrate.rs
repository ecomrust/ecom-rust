use ecom_db::Dialect;
use ecom_test_support::{TestDb, test_dialect};
use sea_orm::{ConnectionTrait, Database, DatabaseBackend, Statement};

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
