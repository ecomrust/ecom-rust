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
        Dialect::Sqlite => format!(
            "SELECT count(*) AS n FROM sqlite_master WHERE type = 'table' AND name = '{name}'"
        ),
    };
    let row = db
        .db()
        .conn()
        .query_one_raw(Statement::from_string(backend(), sql))
        .await
        .expect("table lookup")
        .expect("table lookup row");
    let n: i64 = row.try_get("", "n").expect("n");
    n > 0
}

#[tokio::test]
async fn migrate_commerce_creates_catalog_tables() {
    let db = TestDb::new().await;
    ecom_db::require_migrated(db.db())
        .await
        .expect("database is migrated");
    for name in [
        "products",
        "files",
        "product_publications",
        "search_documents",
        "prices",
        "stock_levels",
    ] {
        assert!(table_exists(&db, name).await, "{name} must exist");
    }
    if test_dialect() == Dialect::Sqlite {
        assert!(
            table_exists(&db, "search_documents_fts").await,
            "sqlite search_documents_fts must exist"
        );
    }
}
