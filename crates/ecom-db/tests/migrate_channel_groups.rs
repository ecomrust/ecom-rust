use ecom_db::Dialect;
use ecom_test_support::{TestDb, test_dialect};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};

fn backend() -> DatabaseBackend {
    match test_dialect() {
        Dialect::Postgres => DatabaseBackend::Postgres,
        Dialect::Sqlite => DatabaseBackend::Sqlite,
    }
}

async fn table_exists(db: &TestDb, name: &str) -> bool {
    let sql = match test_dialect() {
        Dialect::Postgres => format!(
            "SELECT count(*)::bigint AS n FROM information_schema.tables \
             WHERE table_schema = 'public' AND table_name = '{name}'"
        ),
        Dialect::Sqlite => {
            format!("SELECT count(*) AS n FROM sqlite_master WHERE type = 'table' AND name = '{name}'")
        }
    };
    db.db()
        .conn()
        .query_one_raw(Statement::from_string(backend(), sql))
        .await
        .expect("query")
        .expect("row")
        .try_get::<i64>("", "n")
        .expect("n")
        > 0
}

#[tokio::test]
async fn migrate_creates_channel_customer_groups() {
    let db = TestDb::new().await;
    assert!(
        table_exists(&db, "channel_customer_groups").await,
        "channel_customer_groups must exist"
    );
}
