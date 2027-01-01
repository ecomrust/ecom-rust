use ecom_plugin_host::{FIXTURE_TRAP_HOOK_WASM, Host};
use ecom_test_support::TestDb;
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
        "ecom-policy-cli-{}-{}",
        std::process::id(),
        Uuid::now_v7()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("fixture dir");
    fs::write(
        dir.join("plugin.toml"),
        "id = \"acme.trap\"\nversion = \"0.1.0\"\nhost_api = \"^1.0\"\nname = \"Trap\"\n\
         component = \"component.wasm\"\n\
         [[extensions]]\npoint = \"hook:carts.add_item.validate\"\npriority = 100\n",
    )
    .expect("manifest");
    fs::write(dir.join("component.wasm"), FIXTURE_TRAP_HOOK_WASM).expect("component");
    dir
}

#[tokio::test]
async fn cli_operator_override_wins() {
    let db = TestDb::new().await;
    configure(&db);
    let dir = fixture_dir();
    ecom_app::plugin_install_with(dir.to_str().unwrap(), true)
        .await
        .expect("install");
    ecom_app::plugin_policy("acme.trap", "hook:carts.add_item.validate", "skip", None)
        .await
        .expect("policy");
    let host = Host::new(db.db().clone()).expect("host");
    host.reload_installed().await.expect("reload");
    assert_eq!(
        host.effective_policy("acme.trap", "hook:carts.add_item.validate")
            .await
            .expect("effective"),
        "skip"
    );
    let _ = fs::remove_dir_all(&dir);
}
