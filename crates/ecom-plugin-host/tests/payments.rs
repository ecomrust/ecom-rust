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
    static BUILT: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    let dir = fixture_dir();
    BUILT.get_or_init(|| {
        build_fixture_guest(&dir);
    });
    stage_fixture(&dir)
}

fn build_fixture_guest(dir: &Path) {
    let status = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .args([
            "build",
            "--manifest-path",
            dir.join("Cargo.toml").to_str().unwrap(),
            "--target",
            "wasm32-wasip2",
        ])
        .env("CARGO_ENCODED_RUSTFLAGS", "--cfg\u{1f}ecom_plugin_payment")
        .env_remove("RUSTFLAGS")
        .status()
        .expect("build fixture payment guest");
    assert!(status.success(), "fixture payment guest build failed");
    let built = dir.join("target/wasm32-wasip2/debug/ecom_fixture_payment.wasm");
    assert!(built.is_file(), "fixture guest did not emit wasm");
}

fn stage_fixture(dir: &Path) -> PathBuf {
    let built = dir.join("target/wasm32-wasip2/debug/ecom_fixture_payment.wasm");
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

#[tokio::test]
async fn install_bundled_ecom_payments() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install("bundled:ecom.payments")
        .await
        .expect("install bundled ecom.payments");

    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    let input = serde_json::json!({
        "store_id": tenant.store_id().to_string(),
        "payment_id": "pay_offline",
        "amount": "12.50",
        "currency": "USD",
    })
    .to_string();
    let raw = host
        .invoke_payment_provider("offline", "authorize", &input)
        .await
        .expect("authorize offline guest");
    let body: serde_json::Value = serde_json::from_str(&raw).expect("authorize json");
    assert_eq!(body["outcome"], "succeeded");
    assert_eq!(body["reference"], "offline-pay_offline");
}

#[tokio::test]
async fn bundled_payments_charge_after_new_host() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install("bundled:ecom.payments")
        .await
        .expect("install bundled ecom.payments");
    drop(host);

    let host = Host::new(db.db().clone()).expect("fresh host");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    let input = serde_json::json!({
        "store_id": tenant.store_id().to_string(),
        "payment_id": "pay_reload",
        "amount": "9.00",
        "currency": "USD",
    })
    .to_string();
    let raw = host
        .invoke_payment_provider("offline", "charge", &input)
        .await
        .expect("charge after fresh host reload");
    let body: serde_json::Value = serde_json::from_str(&raw).expect("charge json");
    assert_eq!(body["outcome"], "succeeded");
    assert_eq!(body["reference"], "offline-pay_reload");
}

#[tokio::test]
async fn incompatible_payments_host_api_is_rejected() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let dir = std::env::temp_dir().join(format!("ecom-payments-bad-api-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("fixture dir");
    fs::write(
        dir.join("plugin.toml"),
        r#"id = "ecom.payments"
version = "0.1.0"
host_api = "^2.0"
name = "Offline payments"
component = "component.wasm"

[[providers]]
contract = "payment"
key = "offline"
"#,
    )
    .expect("write manifest");
    fs::write(
        dir.join("component.wasm"),
        ecom_plugin_host::BUNDLED_PAYMENTS_WASM,
    )
    .expect("write component");
    let package = read_package_dir(&dir).expect("package");
    let err = host
        .install_package(package)
        .await
        .expect_err("^2.0 must be rejected");
    assert_eq!(err.code, "incompatible_host_api");
    let unsigned = host
        .install(dir.to_str().expect("path"))
        .await
        .expect_err("unsigned directory stays refused");
    assert_eq!(unsigned.code, "untrusted_publisher");
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn unknown_payment_outcome_is_preserved() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install("bundled:ecom.payments")
        .await
        .expect("install bundled ecom.payments");

    let missing = host
        .invoke_payment_provider(
            "offline",
            "charge",
            r#"{"payment_id":"pay_missing","amount":"10.00","currency":"USD"}"#,
        )
        .await
        .expect_err("invoke without tenant must fail");
    assert_eq!(missing.code, "tenant_required");

    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    let input = serde_json::json!({
        "store_id": tenant.store_id().to_string(),
        "payment_id": "pay_unknown",
        "amount": "10.00",
        "currency": "USD",
        "provider_data": {"outcome": "unknown"},
    })
    .to_string();
    let raw = host
        .invoke_payment_provider("offline", "charge", &input)
        .await
        .expect("unknown outcome stays a result");
    let body: serde_json::Value = serde_json::from_str(&raw).expect("unknown json");
    assert_eq!(body["outcome"], "unknown");
    assert_ne!(body["outcome"], "failed");
}
