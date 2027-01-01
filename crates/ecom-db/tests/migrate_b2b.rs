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

const B2B_TABLES: [&str; 8] = [
    "customer_groups",
    "customer_group_members",
    "companies",
    "catalogs",
    "catalog_products",
    "catalog_assignments",
    "catalog_quantity_rules",
    "price_lists",
];

#[tokio::test]
async fn migrate_creates_b2b_tables() {
    let db = TestDb::new().await;
    ecom_db::require_migrated(db.db())
        .await
        .expect("database is migrated");
    for name in B2B_TABLES {
        assert!(table_exists(&db, name).await, "{name} must exist");
    }
    if test_dialect() == Dialect::Postgres {
        for table in B2B_TABLES {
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

struct SeededB2b {
    group: Uuid,
    company: Uuid,
    catalog: Uuid,
}

async fn seed_catalog_fixture(db: &TestDb, store: Uuid, tag: &str) -> SeededB2b {
    let group = Uuid::now_v7();
    let company = Uuid::now_v7();
    let catalog = Uuid::now_v7();
    let now = now_sql();
    let store_sql = uuid_sql(store);
    exec_store(
        db,
        store,
        &format!(
            "INSERT INTO customer_groups (id, store_id, name, created_at, updated_at) \
             VALUES ({}, {store_sql}, 'Wholesale {tag}', {now}, {now})",
            uuid_sql(group)
        ),
    )
    .await
    .expect("insert customer group");
    exec_store(
        db,
        store,
        &format!(
            "INSERT INTO companies (id, store_id, parent_id, root_id, depth, name, kind, po_number_required, created_at, updated_at) \
             VALUES ({id}, {store_sql}, NULL, {id}, 1, 'Acme {tag}', 'company', {po}, {now}, {now})",
            id = uuid_sql(company),
            po = match test_dialect() {
                Dialect::Postgres => "FALSE",
                Dialect::Sqlite => "0",
            }
        ),
    )
    .await
    .expect("insert company");
    exec_store(
        db,
        store,
        &format!(
            "INSERT INTO catalogs (id, store_id, name, created_at, updated_at) \
             VALUES ({}, {store_sql}, 'Trade {tag}', {now}, {now})",
            uuid_sql(catalog)
        ),
    )
    .await
    .expect("insert catalog");
    SeededB2b {
        group,
        company,
        catalog,
    }
}

#[tokio::test]
async fn b2b_rows_stay_in_their_store() {
    let db = TestDb::new().await;
    let stores = seed_two_stores(db.db()).await.expect("seed stores");
    seed_catalog_fixture(&db, stores.store_a, "a").await;
    seed_catalog_fixture(&db, stores.store_b, "b").await;

    for table in ["customer_groups", "companies", "catalogs"] {
        assert_eq!(count_store(&db, stores.store_a, table).await, 1);
        assert_eq!(count_store(&db, stores.store_b, table).await, 1);
    }

    if test_dialect() == Dialect::Postgres {
        let tx = db
            .db()
            .begin_tenant(stores.store_a, "test", true)
            .await
            .expect("begin store A");
        for table in ["customer_groups", "companies", "catalogs"] {
            let foreign: i64 = tx
                .conn()
                .query_one_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    &format!("SELECT count(*)::bigint AS n FROM {table} WHERE store_id = $1::uuid"),
                    [stores.store_b.to_string().into()],
                ))
                .await
                .expect("foreign count")
                .expect("foreign row")
                .try_get("", "n")
                .expect("n");
            assert_eq!(foreign, 0, "store A must not read store B {table}");
        }
        tx.commit().await.expect("commit isolation");
    }
}

#[tokio::test]
async fn catalog_assignment_names_exactly_one_audience() {
    let db = TestDb::new().await;
    let stores = seed_two_stores(db.db()).await.expect("seed stores");
    let seeded = seed_catalog_fixture(&db, stores.store_a, "a").await;
    let now = now_sql();
    let store = uuid_sql(stores.store_a);

    exec_store(
        &db,
        stores.store_a,
        &format!(
            "INSERT INTO catalog_assignments (id, store_id, catalog_id, audience_type, customer_group_id, company_id, created_at, updated_at) \
             VALUES ({}, {store}, {}, 'customer_group', {}, NULL, {now}, {now})",
            uuid_sql(Uuid::now_v7()),
            uuid_sql(seeded.catalog),
            uuid_sql(seeded.group)
        ),
    )
    .await
    .expect("group assignment is allowed");

    let both = exec_store(
        &db,
        stores.store_a,
        &format!(
            "INSERT INTO catalog_assignments (id, store_id, catalog_id, audience_type, customer_group_id, company_id, created_at, updated_at) \
             VALUES ({}, {store}, {}, 'customer_group', {}, {}, {now}, {now})",
            uuid_sql(Uuid::now_v7()),
            uuid_sql(seeded.catalog),
            uuid_sql(seeded.group),
            uuid_sql(seeded.company)
        ),
    )
    .await;
    assert!(
        both.is_err(),
        "assignment must not name both a group and a company"
    );

    let neither = exec_store(
        &db,
        stores.store_a,
        &format!(
            "INSERT INTO catalog_assignments (id, store_id, catalog_id, audience_type, customer_group_id, company_id, created_at, updated_at) \
             VALUES ({}, {store}, {}, 'company', NULL, NULL, {now}, {now})",
            uuid_sql(Uuid::now_v7()),
            uuid_sql(seeded.catalog)
        ),
    )
    .await;
    assert!(
        neither.is_err(),
        "assignment must name a group or a company"
    );
}

#[tokio::test]
async fn company_root_and_depth_are_constrained() {
    let db = TestDb::new().await;
    let stores = seed_two_stores(db.db()).await.expect("seed stores");
    let now = now_sql();
    let store = uuid_sql(stores.store_a);
    let po = match test_dialect() {
        Dialect::Postgres => "FALSE",
        Dialect::Sqlite => "0",
    };

    let division = Uuid::now_v7();
    let root_division = exec_store(
        &db,
        stores.store_a,
        &format!(
            "INSERT INTO companies (id, store_id, parent_id, root_id, depth, name, kind, po_number_required, created_at, updated_at) \
             VALUES ({id}, {store}, NULL, {id}, 1, 'Root division', 'division', {po}, {now}, {now})",
            id = uuid_sql(division)
        ),
    )
    .await;
    assert!(root_division.is_err(), "root kind must be company");

    let parent = Uuid::now_v7();
    exec_store(
        &db,
        stores.store_a,
        &format!(
            "INSERT INTO companies (id, store_id, parent_id, root_id, depth, name, kind, po_number_required, created_at, updated_at) \
             VALUES ({id}, {store}, NULL, {id}, 1, 'Parent', 'company', {po}, {now}, {now})",
            id = uuid_sql(parent)
        ),
    )
    .await
    .expect("insert parent company");

    let deep = Uuid::now_v7();
    let too_deep = exec_store(
        &db,
        stores.store_a,
        &format!(
            "INSERT INTO companies (id, store_id, parent_id, root_id, depth, name, kind, po_number_required, created_at, updated_at) \
             VALUES ({id}, {store}, {parent}, {parent}, 6, 'Too deep', 'division', {po}, {now}, {now})",
            id = uuid_sql(deep),
            parent = uuid_sql(parent)
        ),
    )
    .await;
    assert!(too_deep.is_err(), "company depth must be at most 5");
}

#[tokio::test]
async fn price_list_can_own_a_catalog_and_base_prices_stay_unlisted() {
    let db = TestDb::new().await;
    let stores = seed_two_stores(db.db()).await.expect("seed stores");
    let seeded = seed_catalog_fixture(&db, stores.store_a, "a").await;
    let now = now_sql();
    let store = uuid_sql(stores.store_a);
    let list = Uuid::now_v7();
    let adjust = match test_dialect() {
        Dialect::Postgres => "FALSE",
        Dialect::Sqlite => "0",
    };
    exec_store(
        &db,
        stores.store_a,
        &format!(
            "INSERT INTO price_lists (id, store_id, name, catalog_id, adjust_compare_at, created_at, updated_at) \
             VALUES ({}, {store}, 'Catalog list', {}, {adjust}, {now}, {now})",
            uuid_sql(list),
            uuid_sql(seeded.catalog)
        ),
    )
    .await
    .expect("price list can own a catalog");

    let product = Uuid::now_v7();
    let variant = Uuid::now_v7();
    let price = Uuid::now_v7();
    exec_store(
        &db,
        stores.store_a,
        &format!(
            "INSERT INTO products (id, store_id, name, slug, status, created_at, updated_at) \
             VALUES ({}, {store}, 'Tee', 'tee-b2b', 'active', {now}, {now})",
            uuid_sql(product)
        ),
    )
    .await
    .expect("insert product");
    exec_store(
        &db,
        stores.store_a,
        &format!(
            "INSERT INTO variants (id, store_id, product_id, sku, created_at, updated_at) \
             VALUES ({}, {store}, {}, 'SKU-B2B', {now}, {now})",
            uuid_sql(variant),
            uuid_sql(product)
        ),
    )
    .await
    .expect("insert variant");
    let amount = match test_dialect() {
        Dialect::Postgres => "12.5000",
        Dialect::Sqlite => "125000",
    };
    exec_store(
        &db,
        stores.store_a,
        &format!(
            "INSERT INTO prices (id, store_id, variant_id, price_list_id, currency, amount, min_quantity, created_at, updated_at) \
             VALUES ({}, {store}, {}, NULL, 'USD', {amount}, 1, {now}, {now})",
            uuid_sql(price),
            uuid_sql(variant)
        ),
    )
    .await
    .expect("base price stays price_list_id null");

    let listed = scalar_i64(
        &db,
        &format!(
            "SELECT CAST(count(*) AS BIGINT) AS n FROM prices WHERE store_id = {store} AND price_list_id IS NULL AND id = {}",
            uuid_sql(price)
        ),
    )
    .await;
    // PostgreSQL FORCE RLS hides rows without app.store_id; count through the tenant.
    if test_dialect() == Dialect::Postgres {
        let n = {
            let tx = db
                .db()
                .begin_tenant(stores.store_a, "test", true)
                .await
                .expect("begin");
            let n: i64 = tx
                .conn()
                .query_one_raw(Statement::from_string(
                    DatabaseBackend::Postgres,
                    format!(
                        "SELECT count(*)::bigint AS n FROM prices WHERE store_id = {store} AND price_list_id IS NULL AND id = {}",
                        uuid_sql(price)
                    ),
                ))
                .await
                .expect("price count")
                .expect("row")
                .try_get("", "n")
                .expect("n");
            tx.commit().await.expect("commit");
            n
        };
        assert_eq!(n, 1);
    } else {
        assert_eq!(listed, 1);
    }
}
