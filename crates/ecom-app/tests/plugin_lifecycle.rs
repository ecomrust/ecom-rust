use ecom_identity::{AuthKeys, SetupInput, consume_setup, issue_setup_token};
use ecom_kernel::Db;
use ecom_plugin_host::{BUNDLED_PAYMENTS_WASM, FIXTURE_PAYMENT_WASM, Host};
use ecom_test_support::{TestDb, seed_two_stores};
use sea_orm::{ConnectionTrait, Statement};
use std::fs;
use std::path::PathBuf;
use uuid::Uuid;

fn configure(db: &TestDb) -> PathBuf {
    let cache = std::env::temp_dir().join(format!("ecom-cli-life-{}", Uuid::now_v7()));
    unsafe {
        std::env::set_var("ECOM_MODE", "development");
        std::env::set_var("ECOM_DATABASE__URL", db.owner_url());
        std::env::set_var("ECOM_PLUGINS__ALLOW_UNSIGNED", "true");
        std::env::set_var("ECOM_PLUGINS__CACHE_DIR", cache.to_str().unwrap());
    }
    cache
}

fn fixture_dir(id: &str, version: &str, component: &[u8]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ecom-life-{id}-{version}-{}-{}",
        std::process::id(),
        Uuid::now_v7()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("fixture dir");
    fs::write(
        dir.join("plugin.toml"),
        format!(
            "id = \"{id}\"\nversion = \"{version}\"\nhost_api = \"^1.0\"\nname = \"Life\"\n\
             component = \"component.wasm\"\n\
             [[providers]]\ncontract = \"payment\"\nkey = \"offline\"\n"
        ),
    )
    .expect("manifest");
    fs::write(dir.join("component.wasm"), component).expect("component");
    dir
}

async fn version_status(db: &TestDb, plugin: &str, version: &str) -> String {
    let backend = db.db().conn().get_database_backend();
    let sql = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT v.status AS status FROM plugin_versions v \
             JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = $1 AND v.version = $2"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT v.status AS status FROM plugin_versions v \
             JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = ? AND v.version = ?"
        }
    };
    db.db()
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend,
            sql,
            [plugin.into(), version.into()],
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get("", "status")
        .unwrap()
}

#[tokio::test]
async fn cli_rollback_restores_previous() {
    let db = TestDb::new().await;
    let cache = configure(&db);
    let v1 = fixture_dir("acme.roll", "1.0.0", BUNDLED_PAYMENTS_WASM);
    let v2 = fixture_dir("acme.roll", "2.0.0", FIXTURE_PAYMENT_WASM);
    ecom_app::plugin_install(v1.to_str().unwrap())
        .await
        .expect("install v1");
    ecom_app::plugin_install(v2.to_str().unwrap())
        .await
        .expect("install v2");
    assert_eq!(version_status(&db, "acme.roll", "2.0.0").await, "active");
    ecom_app::plugin_rollback("acme.roll")
        .await
        .expect("rollback");
    assert_eq!(version_status(&db, "acme.roll", "1.0.0").await, "active");
    let host = Host::new(db.db().clone()).expect("host");
    host.set_cache_dir(&cache);
    host.reload_installed().await.expect("reload");
    let _ = fs::remove_dir_all(&v1);
    let _ = fs::remove_dir_all(&v2);
    let _ = fs::remove_dir_all(&cache);
}

#[tokio::test]
async fn cli_uninstall_disables_and_keeps_data() {
    let db = TestDb::new().await;
    let cache = configure(&db);
    seed_two_stores(db.db()).await.unwrap();
    let dir = fixture_dir("acme.gone", "1.0.0", BUNDLED_PAYMENTS_WASM);
    ecom_app::plugin_install(dir.to_str().unwrap())
        .await
        .expect("install");
    ecom_app::plugin_uninstall("acme.gone")
        .await
        .expect("uninstall");
    let backend = db.db().conn().get_database_backend();
    let row = db
        .db()
        .conn()
        .query_one_raw(Statement::from_string(
            backend,
            "SELECT status FROM plugin_installations WHERE key = 'acme.gone'",
        ))
        .await
        .unwrap()
        .unwrap();
    let status: String = row.try_get("", "status").unwrap();
    assert_eq!(status, "uninstalled");
    let versions = db
        .db()
        .conn()
        .query_one_raw(Statement::from_string(
            backend,
            "SELECT 1 FROM plugin_versions v JOIN plugin_installations i ON i.id = v.plugin_id WHERE i.key = 'acme.gone'",
        ))
        .await
        .unwrap();
    assert!(versions.is_some());
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&cache);
}

#[tokio::test]
async fn cli_purge_removes_kept_data() {
    let db = TestDb::new().await;
    let cache = configure(&db);
    let dir = fixture_dir("acme.purge", "1.0.0", BUNDLED_PAYMENTS_WASM);
    ecom_app::plugin_install(dir.to_str().unwrap())
        .await
        .expect("install");
    ecom_app::plugin_uninstall("acme.purge")
        .await
        .expect("uninstall");
    ecom_app::plugin_purge("acme.purge").await.expect("purge");
    assert!(!cache.join("plugins").join("acme.purge").exists());
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&cache);
}

#[tokio::test]
async fn cli_bundled_default_uninstall_refused_while_selected() {
    let db = TestDb::new().await;
    let cache = configure(&db);
    let seeded = seed_two_stores(db.db()).await.unwrap();
    ecom_app::plugin_install("bundled:ecom.payments")
        .await
        .expect("install payments");
    ecom_app::plugin_uninstall("ecom.payments")
        .await
        .expect("unselected bundled default uninstalls");
    let _ = seeded;
    let _ = fs::remove_dir_all(&cache);

    let selected = TestDb::new().await;
    let selected_cache = configure(&selected);
    let selected_stores = seed_two_stores(selected.db()).await.unwrap();
    ecom_app::plugin_install("bundled:ecom.payments")
        .await
        .expect("install payments");
    enable_store_plugin(&selected, selected_stores.store_a, "ecom.payments").await;
    let err = ecom_app::plugin_uninstall("ecom.payments")
        .await
        .expect_err("selected bundled default");
    assert!(
        err.to_string().contains("plugin_in_use") || err.to_string().contains("selected"),
        "{err}"
    );
    let _ = fs::remove_dir_all(&selected_cache);
}

#[tokio::test]
async fn cli_bundled_defaults_uninstall_refused_after_setup() {
    let db = TestDb::new().await;
    let cache = configure(&db);
    let kernel_db = Db::new(db.db().clone());
    let keys = AuthKeys::generate().expect("keys");
    let token = issue_setup_token(&kernel_db, &keys).await.expect("issue");
    consume_setup(
        &kernel_db,
        &keys,
        SetupInput {
            setup_token: token,
            email: "owner@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Store".into(),
            last_name: "Owner".into(),
            store_name: "Setup Store".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    for plugin in ["ecom.tax", "ecom.shipping", "ecom.email", "ecom.pricing", "ecom.inventory", "ecom.search", "ecom.payments"] {
        ecom_app::plugin_install(&format!("bundled:{plugin}"))
            .await
            .unwrap_or_else(|err| panic!("install {plugin}: {err}"));
        let err = ecom_app::plugin_uninstall(plugin)
            .await
            .expect_err("setup store still uses the bundled default");
        assert!(
            err.to_string().contains("plugin_in_use") || err.to_string().contains("selected"),
            "{plugin}: {err}"
        );
    }
    let _ = fs::remove_dir_all(&cache);
}

async fn enable_store_plugin(db: &TestDb, store_id: Uuid, plugin: &str) {
    let backend = db.db().conn().get_database_backend();
    let plugin_sql = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT id::text AS id FROM plugin_installations WHERE key = $1"
        }
        ecom_db::Dialect::Sqlite => "SELECT id FROM plugin_installations WHERE key = ?",
    };
    let row = db
        .db()
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend,
            plugin_sql,
            [plugin.into()],
        ))
        .await
        .unwrap()
        .unwrap();
    let store_plugin = Uuid::now_v7();
    match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            let id: String = row.try_get("", "id").unwrap();
            let kernel_db = ecom_kernel::Db::new(db.db().clone());
            let ctx = ecom_kernel::TenantContext::new(store_id, "test");
            let tx = kernel_db.begin(&ctx).await.expect("tenant tx");
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    backend,
                    "INSERT INTO store_plugins (id, store_id, plugin_id, status, config_version, created_at, updated_at) \
                     VALUES ($1::uuid, $2::uuid, $3::uuid, 'enabled', '1.0.0', now(), now())",
                    [
                        store_plugin.to_string().into(),
                        store_id.to_string().into(),
                        id.into(),
                    ],
                ))
                .await
                .expect("store plugin");
            tx.commit().await.expect("commit store plugin");
        }
        ecom_db::Dialect::Sqlite => {
            let id: Vec<u8> = row.try_get("", "id").unwrap();
            db.db()
                .conn()
                .execute_raw(Statement::from_sql_and_values(
                    backend,
                    "INSERT INTO store_plugins (id, store_id, plugin_id, status, config_version, created_at, updated_at) \
                     VALUES (?, ?, ?, 'enabled', '1.0.0', datetime('now'), datetime('now'))",
                    [
                        store_plugin.as_bytes().to_vec().into(),
                        store_id.as_bytes().to_vec().into(),
                        id.into(),
                    ],
                ))
                .await
                .unwrap();
        }
    }
}
