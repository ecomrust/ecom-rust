use ecom_kernel::{PluginHost, TenantContext};
use ecom_plugin_host::{Host, read_package_dir};
use ecom_test_support::TestDb;
use std::fs;
use std::path::PathBuf;
use uuid::Uuid;

fn build_fixture() -> PathBuf {
    let staged = std::env::temp_dir().join(format!("ecom-payment-fixture-{}", std::process::id()));
    let _ = fs::remove_dir_all(&staged);
    fs::create_dir_all(&staged).expect("stage fixture");
    fs::write(
        staged.join("plugin.toml"),
        include_str!(concat!(env!("OUT_DIR"), "/payment-charge/plugin.toml")),
    )
    .expect("write fixture manifest");
    fs::write(
        staged.join("component.wasm"),
        include_bytes!(concat!(env!("OUT_DIR"), "/payment-charge/component.wasm")),
    )
    .expect("write fixture component");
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
    let info = host
        .provider_info("payment", "offline")
        .await
        .expect("provider info");
    assert_eq!(info.storefront_adapter.as_deref(), Some("offline"));
    assert_eq!(info.features, ["source_optional"]);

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

    host.reload_installed().await.expect("reload again");
    let raw = host
        .invoke_payment_provider("offline", "authorize", &input)
        .await
        .expect("authorize after a second reload");
    let body: serde_json::Value = serde_json::from_str(&raw).expect("authorize json");
    assert_eq!(body["outcome"], "succeeded");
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

#[tokio::test]
async fn invoke_provider_preserves_refused() {
    use ecom_kernel::ProviderCall;
    use serde_json::json;
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let staged = build_fixture();
    host.install_package(read_package_dir(&staged).expect("fixture package"))
        .await
        .expect("install fixture payment guest");
    let _ = fs::remove_dir_all(&staged);
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    let call = |operation: &str, payload: serde_json::Value| {
        host.invoke_provider(
            &tenant,
            ProviderCall {
                contract: "payment".into(),
                provider: "ecom.fixture.payment:offline".into(),
                operation: operation.into(),
                payload,
                ..Default::default()
            },
        )
    };
    let modify = json!({
        "payment_id": "pay_1",
        "reference": "ref_1",
        "operation_id": "op_1",
        "provider_data": {},
    });

    let refused = call("capture", modify.clone()).await.expect_err("refused");
    assert_eq!(refused.code, "refused");
    assert!(refused.message.contains("declined"), "{refused}");
    let ambiguous = call("void", modify).await.expect_err("ambiguous");
    assert_eq!(
        (ambiguous.code, ambiguous.message.as_str()),
        ("ambiguous", "ref_1")
    );

    let webhook = call(
        "parse-webhook",
        json!({"headers": [["stripe-signature", "t=1"]], "body": b"evt".to_vec()}),
    )
    .await
    .expect("webhook");
    assert_eq!(webhook["accepted"]["event_id"], "stripe-signature=t=1");
    assert_eq!(
        webhook["accepted"]["events"][0]["modification"]["action"],
        "refund-succeeded"
    );
    assert_eq!(
        webhook["accepted"]["events"][0]["modification"]["reference"],
        "evt"
    );

    let invalid = call("capture", json!({}))
        .await
        .expect_err("missing fields");
    assert_eq!(invalid.code, "invalid");
    let missing = call("nope", json!(null))
        .await
        .expect_err("unknown operation");
    assert_eq!(missing.code, "plugin_unavailable");
}
