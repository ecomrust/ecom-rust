use ecom_db::Dialect;
use ecom_test_support::{TestDb, test_dialect};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};

fn backend() -> DatabaseBackend {
    match test_dialect() {
        Dialect::Postgres => DatabaseBackend::Postgres,
        Dialect::Sqlite => DatabaseBackend::Sqlite,
    }
}

async fn column_exists(db: &TestDb, table: &str, column: &str) -> bool {
    let sql = match test_dialect() {
        Dialect::Postgres => format!(
            "SELECT count(*)::bigint AS n FROM information_schema.columns \
             WHERE table_schema = 'public' AND table_name = '{table}' AND column_name = '{column}'"
        ),
        Dialect::Sqlite => {
            format!(
                "SELECT count(*) AS n FROM pragma_table_info('{table}') WHERE name = '{column}'"
            )
        }
    };
    let row = db
        .db()
        .conn()
        .query_one_raw(Statement::from_string(backend(), sql))
        .await
        .expect("column lookup")
        .expect("column lookup row");
    let n: i64 = row.try_get("", "n").expect("n");
    n > 0
}

async fn index_exists(db: &TestDb, name: &str) -> bool {
    let sql = match test_dialect() {
        Dialect::Postgres => format!(
            "SELECT count(*)::bigint AS n FROM pg_indexes \
             WHERE schemaname = 'public' AND indexname = '{name}'"
        ),
        Dialect::Sqlite => format!(
            "SELECT count(*) AS n FROM sqlite_master WHERE type = 'index' AND name = '{name}'"
        ),
    };
    let row = db
        .db()
        .conn()
        .query_one_raw(Statement::from_string(backend(), sql))
        .await
        .expect("index lookup")
        .expect("index lookup row");
    let n: i64 = row.try_get("", "n").expect("n");
    n > 0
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
    assert!(table_exists(&db, "orders").await, "orders must exist");
    assert!(
        index_exists(&db, "orders_store_cart").await,
        "orders unique cart index must exist"
    );
    assert!(
        column_exists(&db, "payments", "outcome_unknown").await,
        "payments.outcome_unknown must exist"
    );
    assert!(
        column_exists(&db, "carts", "company_id").await,
        "carts.company_id must exist"
    );
    assert!(
        column_exists(&db, "markets", "return_window_days").await,
        "markets.return_window_days must exist"
    );
    assert!(
        index_exists(&db, "carts_store_token_hash").await,
        "carts token_hash uniqueness must remain"
    );
    if test_dialect() == Dialect::Postgres {
        for table in ["products", "payments"] {
            let row = db
                .db()
                .conn()
                .query_one_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "SELECT c.relforcerowsecurity \
                     FROM pg_class c \
                     JOIN pg_namespace n ON n.oid = c.relnamespace \
                     WHERE n.nspname = 'public' AND c.relname = $1",
                    [table.into()],
                ))
                .await
                .expect("rls catalog")
                .unwrap_or_else(|| panic!("{table} exists"));
            let forced: bool = row
                .try_get("", "relforcerowsecurity")
                .expect("relforcerowsecurity");
            assert!(forced, "{table} must FORCE ROW LEVEL SECURITY");
        }
    }
}
