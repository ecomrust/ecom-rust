use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ecom_api::{AppState, build_router};
use ecom_identity::{AuthKeys, SetupInput, consume_setup, issue_setup_token};
use ecom_kernel::{
    CoreServices, Db, Kernel, PluginHost, PluginInvokeError, PluginSnapshot, Plugins, ProviderCall,
    ProviderInfo, TenantContext, current_plugin_snapshot,
};
use ecom_plugin_host::{
    BUNDLED_PAYMENTS_MANIFEST, FIXTURE_PAYMENT_WASM, Host, HostConfig, Package, parse_manifest,
};
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use sea_orm::{ConnectionTrait, Statement};
use tokio::sync::Mutex;
use tower::ServiceExt;
use uuid::Uuid;

struct RecordingHost {
    snapshots: AtomicU64,
}

#[async_trait::async_trait]
impl PluginHost for RecordingHost {
    fn snapshot(&self) -> PluginSnapshot {
        self.snapshots.fetch_add(1, Ordering::SeqCst);
        PluginSnapshot::new(7)
    }
}

struct SwapHost {
    inner: Host,
    armed: AtomicBool,
    swapped: AtomicBool,
    pins: Mutex<Vec<Option<u64>>>,
}

impl SwapHost {
    async fn note_and_swap(&self, contract: &str) {
        let _ = contract;
        if !self.armed.load(Ordering::SeqCst) {
            return;
        }
        self.pins
            .lock()
            .await
            .push(current_plugin_snapshot().map(|snapshot| snapshot.generation()));
        if self
            .swapped
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            let manifest =
                BUNDLED_PAYMENTS_MANIFEST.replace("version = \"0.3.1\"", "version = \"0.3.2\"");
            self.inner
                .install_package(Package {
                    manifest: parse_manifest(&manifest).expect("successor manifest"),
                    manifest_toml: manifest,
                    component: FIXTURE_PAYMENT_WASM.to_vec(),
                    source_kind: "file",
                    source_ref: "swap".into(),
                    bundled: false,
                    digest: None,
                    archive: None,
                    publisher_key_id: None,
                    migrations: Vec::new(),
                })
                .await
                .expect("swap payments");
        }
    }
}

#[async_trait::async_trait]
impl PluginHost for SwapHost {
    fn snapshot(&self) -> PluginSnapshot {
        self.inner.snapshot()
    }

    async fn invoke_provider(
        &self,
        tenant: &TenantContext,
        call: ProviderCall,
    ) -> Result<serde_json::Value, PluginInvokeError> {
        self.note_and_swap(&call.contract).await;
        self.inner.invoke_provider(tenant, call).await
    }

    async fn provider_info(&self, contract: &str, provider: &str) -> Option<ProviderInfo> {
        self.note_and_swap(contract).await;
        self.inner.provider_info(contract, provider).await
    }

    async fn providers(&self, contract: &str) -> Vec<ProviderInfo> {
        self.inner.providers(contract).await
    }

    fn attach_core_services(&self, services: Arc<dyn CoreServices>) {
        self.inner.attach_core_services(services);
    }

    async fn invoke_payment_provider(
        &self,
        provider: &str,
        operation: &str,
        input: &str,
    ) -> Result<String, PluginInvokeError> {
        self.note_and_swap("payment").await;
        self.inner
            .invoke_payment_provider(provider, operation, input)
            .await
    }
}

#[tokio::test]
async fn middleware_stores_snapshot() {
    let src = include_str!("../src/middleware.rs");
    assert!(
        !src.contains("pub struct PluginSnapshot;"),
        "middleware must store the kernel registry snapshot"
    );
    assert!(src.contains("state.kernel.plugins.snapshot()"));

    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().expect("keys");
    let token = issue_setup_token(&db, &keys).await.expect("issue");
    let setup = consume_setup(
        &db,
        &keys,
        SetupInput {
            setup_token: token,
            email: "store@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Store".into(),
            last_name: "Owner".into(),
            store_name: "Storefront".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let host = Arc::new(RecordingHost {
        snapshots: AtomicU64::new(0),
    });
    let kernel = Kernel::new(db, Arc::new(Plugins::new(host.clone())));
    let app = build_router(AppState::new(kernel.db.clone(), keys, kernel));
    let response = app
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/v1/store")
                .header("x-ecom-api-key", setup.publishable_key)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(host.snapshots.load(Ordering::SeqCst) >= 1);
}

#[tokio::test]
async fn mutating_request_keeps_pinned_snapshot() {
    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().expect("keys");
    let token = issue_setup_token(&db, &keys).await.expect("issue");
    let setup = consume_setup(
        &db,
        &keys,
        SetupInput {
            setup_token: token,
            email: "swap@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Swap".into(),
            last_name: "Shop".into(),
            store_name: "Swap Store".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let mock = ecom_test_support::stripe_mock::StripeMock::start().await;
    let host = Host::new(test_db.db().clone()).expect("host");
    let mail = std::env::temp_dir().join(format!("ecom-snap-mail-{}", setup.store_id));
    host.configure(HostConfig {
        development: true,
        mail_sink_dir: Some(mail),
        dev_http_overrides: [("api.stripe.com".into(), mock.url())]
            .into_iter()
            .collect(),
        ..Default::default()
    });
    host.ensure_default_bundled()
        .await
        .expect("bundled plugins");
    host.install("bundled:ecom.stripe")
        .await
        .expect("install stripe");
    host.reload_installed().await.expect("reload");
    let start = host.snapshot().generation();
    let recorder = Arc::new(SwapHost {
        inner: host.clone(),
        armed: AtomicBool::new(false),
        swapped: AtomicBool::new(false),
        pins: Mutex::new(Vec::new()),
    });
    let files = std::env::temp_dir().join(format!("ecom-snap-files-{}", setup.store_id));
    let plugins = Arc::new(Plugins::new(recorder.clone()));
    let state = AppState::commerce_with_plugins(db.clone(), keys, files, plugins);
    let app = build_router(state);

    let admin = [
        ("authorization", format!("Bearer {}", setup.access_token)),
        ("x-ecom-store-id", setup.store_id.to_string()),
    ];
    let (status, created) = call(
        app.clone(),
        "POST",
        "/api/v1/admin/products",
        &admin,
        Some(serde_json::json!({ "name": "Tote", "stock": 3, "price": { "amount": "18.00", "currency": "USD" } })),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let product = created["id"].as_str().unwrap().to_string();
    let variant = created["default_variant_id"].as_str().unwrap().to_string();
    let (status, activated) = call(
        app.clone(),
        "POST",
        &format!("/api/v1/admin/products/{product}/activate"),
        &admin,
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{activated}");

    let guest_key = [("x-ecom-api-key", setup.publishable_key.clone())];
    let (status, cart) = call(
        app.clone(),
        "POST",
        "/api/v1/store/carts",
        &guest_key,
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 201, "{cart}");
    let cart_id = cart["id"].as_str().unwrap().to_string();
    let cart_token = cart["token"].as_str().unwrap().to_string();
    let guest = [
        ("x-ecom-api-key", setup.publishable_key.clone()),
        ("x-ecom-cart-token", cart_token),
    ];
    let (status, added) = call(
        app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/items"),
        &guest,
        Some(serde_json::json!({ "variant_id": variant, "quantity": 1 })),
    )
    .await;
    assert_eq!(status, 200, "{added}");
    let method = default_delivery(&db, setup.store_id).await;
    let (status, patched) = call(
        app.clone(),
        "PATCH",
        &format!("/api/v1/store/carts/{cart_id}"),
        &guest,
        Some(serde_json::json!({
            "email": "buyer@example.com",
            "delivery_method_id": method,
            "shipping_address": {
                "first_name": "Ada",
                "last_name": "Buyer",
                "address1": "1 Main",
                "city": "Austin",
                "postal_code": "78701",
                "country_code": "US"
            }
        })),
    )
    .await;
    assert_eq!(status, 200, "{patched}");
    let (status, method_created) = call(
        app.clone(),
        "POST",
        "/api/v1/admin/payment_methods",
        &admin,
        Some(serde_json::json!({
            "provider": "ecom.stripe:checkout",
            "name": "Card",
            "active": true,
            "secrets": {
                "secret_key": ecom_test_support::stripe_mock::SECRET_KEY,
                "webhook_secret": ecom_test_support::stripe_mock::WEBHOOK_SECRET
            }
        })),
    )
    .await;
    assert_eq!(status, 201, "{method_created}");
    let (status, store) = call(app.clone(), "GET", "/api/v1/admin/store", &admin, None).await;
    assert_eq!(status, 200, "{store}");
    let (status, stored) = call(
        app.clone(),
        "PATCH",
        "/api/v1/admin/store",
        &admin,
        Some(serde_json::json!({
            "storefront_url": "https://shop.example",
            "lock_version": store["lock_version"]
        })),
    )
    .await;
    assert_eq!(status, 200, "{stored}");

    recorder.armed.store(true, Ordering::SeqCst);
    let (status, session) = call(
        app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/payment_sessions"),
        &guest,
        Some(serde_json::json!({
            "payment_method_id": method_created["id"],
            "return_url": "https://shop.example/us/en/confirm-payment/cart"
        })),
    )
    .await;
    assert_eq!(status, 201, "{session}");
    let pins = recorder.pins.lock().await.clone();
    assert!(
        pins.len() >= 2,
        "mutating session create must make two provider calls, got {pins:?} session={session}"
    );
    assert!(
        pins.iter().all(|pin| *pin == Some(start)),
        "both payment calls must keep the request snapshot {start}, got {pins:?}"
    );
    assert_ne!(
        host.snapshot().generation(),
        start,
        "the live snapshot must move after the swap"
    );
}

async fn call(
    app: axum::Router,
    method: &str,
    uri: &str,
    headers: &[(&str, String)],
    body: Option<serde_json::Value>,
) -> (u16, serde_json::Value) {
    let mut builder = axum::http::Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, value);
    }
    let bytes = body
        .map(|value| serde_json::to_vec(&value).unwrap())
        .unwrap_or_default();
    if !bytes.is_empty() {
        builder = builder.header("content-type", "application/json");
    }
    let response = app
        .oneshot(builder.body(axum::body::Body::from(bytes)).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, json)
}

async fn default_delivery(db: &Db, store_id: Uuid) -> String {
    let ctx = TenantContext::new(store_id, "test");
    let tx = db.begin_read(&ctx).await.expect("read");
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT id FROM delivery_methods WHERE store_id = $1::uuid AND is_default"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT id FROM delivery_methods WHERE store_id = ? AND is_default = 1"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            match tx.dialect() {
                ecom_db::Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
                ecom_db::Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
            },
            sql,
            [match tx.dialect() {
                ecom_db::Dialect::Postgres => store_id.to_string().into(),
                ecom_db::Dialect::Sqlite => store_id.as_bytes().to_vec().into(),
            }],
        ))
        .await
        .expect("method query")
        .expect("seeded method");
    tx.commit().await.expect("commit");
    if let Ok(id) = row.try_get::<Uuid>("", "id") {
        return id.to_string();
    }
    if let Ok(raw) = row.try_get::<String>("", "id") {
        return raw;
    }
    let bytes: Vec<u8> = row.try_get("", "id").expect("id");
    Uuid::from_slice(&bytes).unwrap().to_string()
}
