use ecom_db::Dialect;
use ecom_test_support::{TestDb, test_dialect};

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
