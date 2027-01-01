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

#[tokio::test]
async fn stock_movements_are_append_only() {
    let db = TestDb::new().await;
    for column in [
        "company",
        "address1",
        "address2",
        "city",
        "state_code",
        "state_name",
        "postal_code",
        "phone",
        "country_code",
        "pickup_enabled",
        "pickup_stock_policy",
        "pickup_ready_in_minutes",
        "pickup_instructions",
        "returns_enabled",
    ] {
        assert!(column_exists(&db, "stock_locations", column).await, "{column}");
    }
    let store_id = ecom_test_support::seed_two_stores(db.db()).await.unwrap().store_a;
    let literal = |id: uuid::Uuid| match test_dialect() {
        Dialect::Postgres => format!("'{id}'::uuid"),
        Dialect::Sqlite => format!("x'{}'", id.simple()),
    };
    let now = match test_dialect() {
        Dialect::Postgres => "now()",
        Dialect::Sqlite => "datetime('now')",
    };
    let store = literal(store_id);
    let id = literal(uuid::Uuid::now_v7());
    let level = literal(uuid::Uuid::now_v7());
    let insert = format!(
        "INSERT INTO stock_movements (id, store_id, stock_level_id, kind, quantity, reason, created_at, updated_at) \
         VALUES ({id}, {store}, {level}, 'adjusted', 4, 'count', {now}, {now})"
    );
    let tx = db.db().begin_tenant(store_id, "test", false).await.unwrap();
    tx.conn().execute_unprepared(&insert).await.unwrap();
    tx.commit().await.unwrap();

    let mut rewrites = vec![
        format!("UPDATE stock_movements SET quantity = 9 WHERE store_id = {store}"),
        format!("DELETE FROM stock_movements WHERE store_id = {store}"),
    ];
    if test_dialect() == Dialect::Sqlite {
        rewrites.push(insert.replace("INSERT", "INSERT OR REPLACE"));
    }
    // A second migrate runs grant_app again.
    for _ in 0..2 {
        for sql in &rewrites {
            let tx = db.db().begin_tenant(store_id, "test", false).await.unwrap();
            let err = tx.conn().execute_unprepared(sql).await.expect_err(sql);
            assert!(err.to_string().contains("append-only"), "{err}");
            tx.rollback().await.unwrap();
        }
        ecom_db::migrate(db.owner_url()).await.unwrap();
    }
    let tx = db.db().begin_tenant(store_id, "test", true).await.unwrap();
    let row = tx
        .conn()
        .query_one_raw(Statement::from_string(
            backend(),
            format!("SELECT quantity FROM stock_movements WHERE store_id = {store}"),
        ))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.try_get::<i32>("", "quantity").unwrap(), 4);
}

#[tokio::test]
async fn stored_value_lookups_are_indexed() {
    let db = TestDb::new().await;
    for (table, column) in [("gift_card_holds", "gift_card_id"), ("store_credit_events", "store_credit_id"), ("store_credits", "customer_id")] {
        let name = format!("{table}_{column}_idx");
        let sql = match test_dialect() {
            Dialect::Postgres => format!("SELECT indexdef AS def FROM pg_indexes WHERE schemaname = 'public' AND indexname = '{name}'"),
            Dialect::Sqlite => format!("SELECT sql AS def FROM sqlite_master WHERE type = 'index' AND name = '{name}'"),
        };
        let row = db.db().conn().query_one_raw(Statement::from_string(backend(), sql)).await.unwrap().expect("index");
        let def: String = row.try_get("", "def").unwrap();
        assert!(def.ends_with(&format!("(store_id, {column})")), "{def}");
    }
    assert!(column_exists(&db, "carts", "stored_value_lost").await);
    assert!(column_exists(&db, "payment_sessions", "stored_value_owner_id").await);
}
