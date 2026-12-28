use ecom_kernel::{PluginHost, TenantContext};
use ecom_plugin_host::{Host, read_package_dir};
use ecom_test_support::TestDb;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use uuid::Uuid;

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/payment-charge")
}

fn build_fixture() -> PathBuf {
    let dir = fixture_dir();
    let status = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .args([
            "build",
            "--manifest-path",
            dir.join("Cargo.toml").to_str().unwrap(),
            "--target",
            "wasm32-wasip2",
        ])
        .env("RUSTFLAGS", "--cfg ecom_plugin_payment")
        .status()
        .expect("build fixture payment guest");
    assert!(status.success(), "fixture payment guest build failed");
    let built = dir.join("target/wasm32-wasip2/debug/ecom_fixture_payment.wasm");
    assert!(built.is_file(), "fixture guest did not emit wasm");
    let staged = std::env::temp_dir().join(format!("ecom-payment-fixture-{}", std::process::id()));
    let _ = fs::remove_dir_all(&staged);
    fs::create_dir_all(&staged).expect("stage fixture");
    fs::copy(dir.join("plugin.toml"), staged.join("plugin.toml")).expect("copy manifest");
    fs::copy(&built, staged.join("component.wasm")).expect("copy component");
    staged
}

#[tokio::test]
async fn payment_fixture_charge_succeeds() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let staged = build_fixture();
    let package = read_package_dir(&staged).expect("fixture package");
    host.install_package(package)
        .await
        .expect("install fixture payment guest");

    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    let input = serde_json::json!({
        "store_id": tenant.store_id().to_string(),
        "payment_id": "pay_1",
        "payment_number": "P1",
        "amount": "10.00",
        "currency": "USD",
    })
    .to_string();
    let raw = host
        .invoke_payment_provider("offline", "charge", &input)
        .await
        .expect("charge fixture guest");
    let body: serde_json::Value = serde_json::from_str(&raw).expect("charge json");
    assert_eq!(body["outcome"], "succeeded");
    assert_eq!(body["reference"], "fixture-charge-pay_1");
    let _ = fs::remove_dir_all(&staged);
}
