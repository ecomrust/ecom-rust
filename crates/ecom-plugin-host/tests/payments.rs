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

mod stripe {
    use super::*;
    use ecom_kernel::ports::dto::{ProviderRef, WorkflowError};
    use ecom_kernel::{CoreServices, PluginInvokeError, ProviderCall};
    use ecom_plugin_host::HostConfig;
    use ecom_test_support::stripe_mock::{SECRET_KEY, StripeMock, WEBHOOK_SECRET, signature};
    use serde_json::{Value, json};

    struct Secrets;

    #[async_trait::async_trait]
    impl CoreServices for Secrets {
        async fn binding_secret(&self, _: &TenantContext, provider: &ProviderRef, owner: Option<&str>, key: &str) -> Result<Option<String>, WorkflowError> {
            assert_eq!((provider.plugin_id.as_str(), owner), ("ecom.stripe", Some("pm_1")));
            Ok(match key {
                "secret_key" => Some(SECRET_KEY.into()),
                "webhook_secret" => Some(WEBHOOK_SECRET.into()),
                _ => None,
            })
        }
    }

    struct Gateway {
        db: PathBuf,
        host: Host,
        mock: StripeMock,
        tenant: TenantContext,
    }

    impl Drop for Gateway {
        fn drop(&mut self) {
            for suffix in ["", "-wal", "-shm"] {
                let _ = fs::remove_file(format!("{}{suffix}", self.db.display()));
            }
        }
    }

    impl Gateway {
        async fn new() -> Self {
            // Only the plugin registry is needed, so a private SQLite file serves.
            let db = std::env::temp_dir().join(format!("ecom-stripe-{}.sqlite", Uuid::now_v7()));
            let url = format!("sqlite://{}?mode=rwc", db.display());
            ecom_db::migrate(&url).await.expect("migrate");
            let host = Host::new(ecom_db::connect(&url).await.expect("connect")).expect("host");
            let mock = StripeMock::start().await;
            host.configure(HostConfig {
                development: true,
                dev_http_overrides: [("api.stripe.com".into(), mock.url())].into(),
                ..Default::default()
            });
            host.attach_core_services(std::sync::Arc::new(Secrets));
            assert!(host.provider_info("payment", "ecom.stripe:checkout").await.is_none());
            host.install("bundled:ecom.stripe").await.expect("install stripe");
            Self { db, host, mock, tenant: TenantContext::new(Uuid::now_v7(), "test") }
        }

        async fn call(&self, operation: &str, key: &str, payload: Value) -> Result<Value, PluginInvokeError> {
            self.host
                .invoke_provider(
                    &self.tenant,
                    ProviderCall {
                        contract: "payment".into(),
                        provider: "ecom.stripe:checkout".into(),
                        owner_id: Some("pm_1".into()),
                        config: json!({}),
                        operation: operation.into(),
                        idempotency_key: key.into(),
                        payload,
                    },
                )
                .await
        }

        async fn create(&self, id: &str, amount: &str, currency: &str, capture: bool) -> Result<Value, PluginInvokeError> {
            let money = json!({"amount": amount, "currency": currency});
            let purchase = json!({
                "id": "cart", "kind": "cart", "currency": currency, "lines": [],
                "item_total": money, "discount_total": money, "shipping_total": money, "tax_total": money, "total": money,
                "custom_fields": "{}", "metadata": "{}",
            });
            let request = json!({
                "session_id": id, "purchase": purchase, "amount": money, "capture_immediately": capture,
                "save_for_unattended": false, "return_url": "https://shop.example/confirm", "client_data": "{}",
            });
            self.call("create-session", &format!("ecom-{id}-create-session"), request).await
        }

        async fn complete(&self, id: &str, state: &Value) -> Value {
            let session = json!({"id": id, "external_id": state["external_id"], "amount": {"amount": "10.00", "currency": "USD"},
                                 "status": "processing", "provider_data": "{}"});
            let payload = json!({"session": session, "client_data": "{\"external_id\":\"cs_forged\"}"});
            self.call("complete-session", "complete", payload).await.expect("complete")
        }

        async fn modify(&self, operation: &str, reference: &Value, amount: Option<&str>) -> Result<Value, PluginInvokeError> {
            let payload = json!({"payment_id": "py", "reference": reference, "operation_id": "op",
                                 "amount": amount.map(|a| json!({"amount": a, "currency": "USD"})), "provider_data": "{}"});
            self.call(operation, &format!("ecom-py-{operation}-op"), payload).await
        }

        async fn webhook(&self, header: &str, body: &[u8]) -> Value {
            self.call("parse-webhook", "hook", json!({"headers": [["stripe-signature", header]], "body": body}))
                .await
                .expect("webhook")
        }

        async fn press(&self, state: &Value, action: &str) -> String {
            let data: Value = serde_json::from_str(state["client_data"].as_str().unwrap()).unwrap();
            self.mock.press(data["redirect_url"].as_str().unwrap(), action).await
        }
    }

    #[tokio::test]
    async fn stripe_minor_units_refuse_inexact() {
        let g = Gateway::new().await;
        for (n, (amount, currency, units)) in [
            ("12.34", "USD", 1234),
            ("12.3400", "USD", 1234),
            ("500", "JPY", 500),
            ("500.00", "JPY", 500),
            ("700", "MGA", 700),
            ("5", "ISK", 500),
            ("8", "UGX", 800),
            ("100", "HUF", 10000),
        ]
        .into_iter()
        .enumerate()
        {
            let state = g.create(&format!("s{n}"), amount, currency, true).await.expect(currency);
            let stored = g.mock.session(state["external_id"].as_str().unwrap()).unwrap();
            assert_eq!(stored["amount_total"], units, "{amount} {currency}");
        }
        let sent = g.mock.requests().len();
        for (amount, currency) in [("1.005", "USD"), ("10.5", "JPY"), ("10.5", "MGA"), ("5.5", "ISK"), ("1.000", "KWD"), ("-1", "USD"), ("0", "USD")] {
            let err = g.create("bad", amount, currency, true).await.unwrap_err();
            assert_eq!(err.code, "refused", "{amount} {currency}: {}", err.message);
        }
        assert_eq!(g.mock.requests().len(), sent);
    }

    #[tokio::test]
    async fn stripe_sessions_settle_from_the_stored_session() {
        let g = Gateway::new().await;
        let state = g.create("one", "10.00", "USD", true).await.unwrap();
        assert_eq!(g.create("one", "10.00", "USD", true).await.unwrap(), state);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        assert!(state["expires_at"].as_i64().unwrap() > now);
        assert_eq!(g.complete("one", &state).await["status"], "pending");
        assert_eq!(g.press(&state, "pay").await, "https://shop.example/confirm?session=one");
        let paid = g.complete("one", &state).await;
        assert_eq!((&paid["status"], &paid["captured"]), (&json!("completed"), &json!(true)));
        assert_eq!(paid["amount"], json!({"amount": "10.00", "currency": "USD"}));

        g.mock.fail_next(500, 1);
        assert_eq!(g.modify("refund", &paid["reference"], Some("4.00")).await.unwrap()["outcome"], "unknown");
        g.mock.fail_next(429, 1);
        let refund = g.modify("refund", &paid["reference"], Some("4.00")).await.unwrap();
        assert_eq!(refund["outcome"], "succeeded");
        assert_eq!(g.mock.refunds()[0]["amount"], 400);
        let keys: Vec<_> = g.mock.requests().into_iter().filter(|r| r.path == "/v1/refunds").map(|r| r.idempotency_key.unwrap()).collect();
        assert_eq!(keys, ["ecom-py-refund-op"; 3]);

        let held = g.create("two", "10.00", "USD", false).await.unwrap();
        g.press(&held, "pay").await;
        let authorized = g.complete("two", &held).await;
        assert_eq!((&authorized["status"], &authorized["captured"]), (&json!("completed"), &json!(false)));
        assert_eq!(g.modify("capture", &authorized["reference"], Some("10.00")).await.unwrap()["outcome"], "succeeded");

        let other = g.create("three", "10.00", "USD", false).await.unwrap();
        g.press(&other, "pay").await;
        let authorized = g.complete("three", &other).await;
        assert_eq!(g.modify("void", &authorized["reference"], None).await.unwrap()["outcome"], "succeeded");

        let open = g.create("four", "10.00", "USD", true).await.unwrap();
        let session = json!({"id": "four", "external_id": open["external_id"], "amount": {"amount": "10.00", "currency": "USD"},
                             "status": "canceled", "provider_data": "{}"});
        assert_eq!(g.call("cancel-session", "c1", session.clone()).await.unwrap(), json!(true));
        assert_eq!(g.call("cancel-session", "c2", session).await.unwrap(), json!(true));
    }

    #[tokio::test]
    async fn stripe_webhooks_are_verified_and_mapped() {
        let g = Gateway::new().await;
        let state = g.create("one", "10.00", "USD", true).await.unwrap();
        g.press(&state, "pending").await;
        let event = g.mock.events()[0].clone();
        let (header, body) = g.mock.signed(&event);
        let parsed = g.webhook(&header, &body).await;
        let session = &parsed["accepted"]["events"][0]["session"];
        assert_eq!(session["action"], "processing");
        assert_eq!(session["settlement"]["captured"], false);
        assert_eq!(session["settlement"]["amount"]["amount"], "10.00");

        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        assert_eq!(g.webhook(&signature("whsec_other", now, &body), &body).await, "bad-signature");
        assert_eq!(g.webhook(&signature(WEBHOOK_SECRET, now - 301, &body), &body).await, "bad-signature");
        assert_eq!(g.webhook("", &body).await, "bad-signature");
        let rolled = format!("{},v1=00", signature(WEBHOOK_SECRET, now - 200, &body));
        assert!(g.webhook(&rolled, &body).await.get("accepted").is_some());

        g.mock.fail_next(500, 1);
        assert_eq!(g.webhook(&header, &body).await, "retry-later");

        let object = g.mock.session(state["external_id"].as_str().unwrap()).unwrap();
        for (kind, action) in [("checkout.session.async_payment_failed", "failed"), ("checkout.session.expired", "canceled")] {
            let (h, b) = g.mock.signed(&g.mock.event(kind, object.clone()));
            assert_eq!(g.webhook(&h, &b).await["accepted"]["events"][0]["session"]["action"], action);
        }
        let refund = json!({"id": "re_1", "status": "succeeded", "payment_intent": "pi_1"});
        let (h, b) = g.mock.signed(&g.mock.event("refund.updated", refund));
        assert_eq!(g.webhook(&h, &b).await["accepted"]["events"][0]["modification"]["action"], "refund-succeeded");
        let bulk: Vec<Value> = (0..400).map(|n| json!({"id": format!("item_{n}"), "amount": n, "name": "something"})).collect();
        let (h, b) = g.mock.signed(&g.mock.event("customer.created", json!({"id": "cus_1", "items": bulk})));
        assert_eq!(g.webhook(&h, &b).await, "ignored");
    }
}
