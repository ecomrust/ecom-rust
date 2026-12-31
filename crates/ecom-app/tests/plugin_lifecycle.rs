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
    seed_two_stores(db.db()).await.unwrap();
    ecom_app::plugin_install("bundled:ecom.payments")
        .await
        .expect("install payments");
    let err = ecom_app::plugin_uninstall("ecom.payments")
        .await
        .expect_err("selected bundled default");
    assert!(
        err.to_string().contains("plugin_in_use") || err.to_string().contains("selected"),
        "{err}"
    );
    let _ = fs::remove_dir_all(&cache);
}
