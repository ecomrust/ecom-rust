use ecom_plugin_host::BUNDLED_TAX_WASM;
use ecom_test_support::TestDb;
use sea_orm::{ConnectionTrait, Statement};
use std::fs;
use std::path::PathBuf;
use uuid::Uuid;

fn configure(db: &TestDb) {
    unsafe {
        std::env::set_var("ECOM_MODE", "development");
        std::env::set_var("ECOM_DATABASE__URL", db.owner_url());
        std::env::set_var("ECOM_PLUGINS__ALLOW_UNSIGNED", "true");
    }
}

fn fixture_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ecom-capability-cli-{}-{}",
        std::process::id(),
        Uuid::now_v7()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("fixture dir");
    fs::write(
        dir.join("plugin.toml"),
        "id = \"acme.caps\"\nversion = \"1.0.0\"\nhost_api = \"^1.0\"\nname = \"Caps\"\n\
         component = \"component.wasm\"\n\
         [capabilities]\nhttp = [\"api.stripe.com\"]\ncore_services = [\"tax\"]\n\
         [[providers]]\ncontract = \"tax\"\nkey = \"internal\"\n",
    )
    .expect("manifest");
    fs::write(dir.join("component.wasm"), BUNDLED_TAX_WASM).expect("component");
    dir
}

async fn version_status(db: &TestDb) -> String {
    let backend = db.db().conn().get_database_backend();
    db.db()
        .conn()
        .query_one_raw(Statement::from_string(
            backend,
            "SELECT v.status AS status FROM plugin_versions v \
             JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = 'acme.caps'",
        ))
        .await
        .expect("status query")
        .expect("version")
        .try_get("", "status")
        .unwrap()
}

#[tokio::test]
async fn cli_grants_one_capability_and_denies_another() {
    let db = TestDb::new().await;
    configure(&db);
    let dir = fixture_dir();
    ecom_app::plugin_install(dir.to_str().unwrap())
        .await
        .expect("install pending plugin");
    assert_eq!(version_status(&db).await, "pending_approval");
    ecom_app::plugin_capability_grant("acme.caps@1.0.0", "core_services", "tax")
        .await
        .expect("grant tax");
    assert_eq!(version_status(&db).await, "pending_approval");
    ecom_app::plugin_capability_deny("acme.caps@1.0.0", "http", "api.stripe.com")
        .await
        .expect("deny http");
    assert_eq!(version_status(&db).await, "active");
    let _ = fs::remove_dir_all(&dir);
}
